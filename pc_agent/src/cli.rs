//! The `knobhub` command-line tool.
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::ops::Range;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use base64::Engine;
use serde_json::Value;
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Security::Cryptography::{BCryptGenRandom, BCRYPT_USE_SYSTEM_PREFERRED_RNG};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

use crate::http::{self, Client};
use crate::{paths, shots};

const USAGE: &str = "\
KnobHub tools

    knobhub screenshot [name]      save a PNG of the knob's screen (the agent must be running)
    knobhub spotify-login [file]   log in to Spotify and save the refresh token in secrets.h
";

pub fn run() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        Some("screenshot") => screenshot(args.get(1).map_or("", String::as_str)),
        Some("spotify-login") => spotify_login(args.get(1).map(PathBuf::from)),
        Some("help" | "--help" | "-h") | None => {
            print!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Some(other) => Err(format!("Unknown command '{other}'.\n\n{USAGE}")),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("{message}");
            ExitCode::FAILURE
        }
    }
}

// ---------- knobhub screenshot ----------

/// Asks the agent for a screenshot. The agent owns the USB port, so it takes
/// the picture and says where it saved it.
fn screenshot(name: &str) -> Result<(), String> {
    let agent = SocketAddr::from(([127, 0, 0, 1], shots::PORT));
    let mut conn = TcpStream::connect_timeout(&agent, Duration::from_secs(2))
        .map_err(|_| "The PC agent isn't running. Start knobhub-agent.exe first.")?;
    let _ = conn.set_read_timeout(Some(shots::REPLY_TIMEOUT + Duration::from_secs(5)));
    conn.write_all(format!("{name}\n").as_bytes()).map_err(|e| e.to_string())?;
    let mut reply = String::new();
    let _ = conn.read_to_string(&mut reply);
    match reply.trim() {
        "" => Err("error: no reply from the agent".into()),
        reply if reply.starts_with("error") => Err(reply.to_string()),
        reply => {
            println!("{reply}");
            Ok(())
        }
    }
}

// ---------- knobhub spotify-login ----------

// In the Spotify developer dashboard, the app's redirect URI must be exactly this.
const REDIRECT_URI: &str = "http://127.0.0.1:8888/callback";
const SCOPES: &str = "user-read-playback-state user-modify-playback-state user-read-currently-playing \
                      user-library-read user-library-modify";

/// Finds `#define NAME "value"` in a C header. Returns the value and where it is in the text.
fn find_define<'a>(text: &'a str, name: &str) -> Option<(&'a str, Range<usize>)> {
    let mut line_start = 0;
    for line in text.split_inclusive('\n') {
        let start = line_start;
        line_start += line.len();
        let after =
            |text: &'a str, word: &str| text.strip_prefix(word).filter(|rest| rest.starts_with(char::is_whitespace));
        let Some(rest) = after(line.trim_start(), "#define").and_then(|rest| after(rest.trim_start(), name)) else {
            continue;
        };
        let Some(value) = rest.trim_start().strip_prefix('"') else { continue };
        let Some(len) = value.find('"') else { continue };
        let at = start + line.len() - value.len();
        return Some((&value[..len], at..at + len));
    }
    None
}

/// What a request to the redirect URI says: the login code, or why there
/// isn't one. None if the request is for something else, such as a favicon.
fn callback_result(target: &str, state: &str) -> Option<Result<String, String>> {
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    if path != "/callback" {
        return None;
    }
    let params: HashMap<String, String> = query
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .map(|(key, value)| (http::percent_decode(key), http::percent_decode(value)))
        .collect();
    Some(if params.get("state").map(String::as_str) != Some(state) {
        Err("state mismatch".into())
    } else if let Some(error) = params.get("error") {
        Err(error.clone())
    } else {
        params.get("code").filter(|code| !code.is_empty()).cloned().ok_or("Spotify sent no code".into())
    })
}

fn respond(mut conn: &TcpStream, status: &str, body: &str) {
    let _ = write!(
        conn,
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
}

/// Waits for the browser to come back from Spotify's login page.
fn wait_for_code(listener: &TcpListener, state: &str) -> Result<String, String> {
    loop {
        let (conn, _) = listener.accept().map_err(|e| e.to_string())?;
        let _ = conn.set_read_timeout(Some(Duration::from_secs(5)));
        let mut reader = BufReader::new(&conn);
        let mut request = String::new();
        if reader.read_line(&mut request).is_err() {
            continue;
        }
        // Take in the rest of the request too. Closing with part of it unread can cut the answer short.
        let mut header = String::new();
        while reader.read_line(&mut header).is_ok_and(|len| len > 2) {
            header.clear();
        }
        let Some(result) = callback_result(request.split_whitespace().nth(1).unwrap_or(""), state) else {
            respond(&conn, "404 Not Found", "");
            continue;
        };
        let message = match &result {
            Ok(_) => "Done. You can close this tab.".to_string(),
            Err(e) => format!("Login failed: {}", e.replace('&', "&amp;").replace('<', "&lt;")),
        };
        respond(&conn, "200 OK", &format!("<h2>{message}</h2>"));
        return result.map_err(|e| format!("Login failed: {e}"));
    }
}

fn random_hex(bytes: usize) -> Result<String, String> {
    let mut buf = vec![0u8; bytes];
    unsafe { BCryptGenRandom(None, &mut buf, BCRYPT_USE_SYSTEM_PREFERRED_RNG) }.ok().map_err(|e| e.to_string())?;
    Ok(buf.iter().map(|byte| format!("{byte:02x}")).collect())
}

/// One-time Spotify login for the knob. Reads the client ID and secret from
/// secrets.h, opens a browser to log in to Spotify, and writes the resulting
/// refresh token back into secrets.h.
fn spotify_login(file: Option<PathBuf>) -> Result<(), String> {
    let secrets = file.unwrap_or_else(|| paths::data_dir().join("../firmware/KnobHub/secrets.h"));
    let mut text = std::fs::read_to_string(&secrets).map_err(|_| {
        format!(
            "Can't read {}.\nCopy firmware/KnobHub/secrets.example.h to secrets.h (same folder) and fill it in first,\n\
             or say where secrets.h is: knobhub spotify-login <file>",
            secrets.display()
        )
    })?;
    let define = |name: &str| find_define(&text, name).map_or(String::new(), |(value, _)| value.to_string());
    let (client_id, client_secret) = (define("SPOTIFY_CLIENT_ID"), define("SPOTIFY_CLIENT_SECRET"));
    if client_id.is_empty() || client_secret.is_empty() {
        return Err("Fill in SPOTIFY_CLIENT_ID and SPOTIFY_CLIENT_SECRET in secrets.h first.".into());
    }
    let Some((_, token_at)) = find_define(&text, "SPOTIFY_REFRESH_TOKEN") else {
        return Err("secrets.h has no SPOTIFY_REFRESH_TOKEN line to fill in. Compare it with secrets.example.h.".into());
    };

    let listener = TcpListener::bind(("127.0.0.1", 8888))
        .map_err(|e| format!("Can't listen on port 8888 for Spotify's answer: {e}"))?;
    let state = random_hex(16)?;
    let query = http::form(&[
        ("client_id", &client_id),
        ("response_type", "code"),
        ("redirect_uri", REDIRECT_URI),
        ("scope", SCOPES),
        ("state", &state),
    ]);
    let url = format!("https://accounts.spotify.com/authorize?{query}");
    println!("Opening Spotify login in your browser. If it doesn't open, visit:\n{url}");
    unsafe { ShellExecuteW(None, w!("open"), &HSTRING::from(&url), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL) };
    let code = wait_for_code(&listener, &state)?;
    drop(listener);

    let refresh =
        exchange_code(&client_id, &client_secret, &code).map_err(|e| format!("Token exchange failed: {e}"))?;
    text.replace_range(token_at, &refresh);
    std::fs::write(&secrets, text).map_err(|e| format!("Can't write {}: {e}", secrets.display()))?;
    println!("Success: refresh token saved to secrets.h");
    Ok(())
}

/// Trades the login code for a refresh token.
fn exchange_code(client_id: &str, client_secret: &str, code: &str) -> Result<String, String> {
    let basic = base64::engine::general_purpose::STANDARD.encode(format!("{client_id}:{client_secret}"));
    let fields = [("grant_type", "authorization_code"), ("code", code), ("redirect_uri", REDIRECT_URI)];
    let response = Client::new(30_000)
        .and_then(|client| {
            client.post_form(
                "https://accounts.spotify.com/api/token",
                &[("Authorization", &format!("Basic {basic}"))],
                &fields,
            )
        })
        .map_err(|e| e.to_string())?;
    if response.status != 200 {
        return Err(format!("{} {}", response.status, response.text()));
    }
    let tokens: Value = serde_json::from_slice(&response.body).map_err(|e| e.to_string())?;
    tokens["refresh_token"].as_str().map(str::to_string).ok_or("Spotify sent no refresh token".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEADER: &str = "// Spotify\r\n#define SPOTIFY_CLIENT_ID      \"abc123\"\r\n  #define SPOTIFY_CLIENT_SECRET \"s3cret\"\r\n\
                          // #define SPOTIFY_REFRESH_TOKEN \"old\"\r\n#define SPOTIFY_REFRESH_TOKEN \"\"\r\n#define WIFI_SSID \"home\"\r\n";

    #[test]
    fn reads_defines() {
        assert_eq!(find_define(HEADER, "SPOTIFY_CLIENT_ID").unwrap().0, "abc123");
        assert_eq!(find_define(HEADER, "SPOTIFY_CLIENT_SECRET").unwrap().0, "s3cret");
        assert_eq!(find_define(HEADER, "SPOTIFY_CLIENT").map(|d| d.0), None); // a whole name, not the start of one
        assert_eq!(find_define(HEADER, "MISSING").map(|d| d.0), None);
    }

    #[test]
    fn fills_in_the_token_and_nothing_else() {
        let (value, at) = find_define(HEADER, "SPOTIFY_REFRESH_TOKEN").unwrap();
        assert_eq!(value, ""); // the real line, not the commented-out one
        let mut text = HEADER.to_string();
        text.replace_range(at, "NEW-token_1");
        assert_eq!(text, HEADER.replace("TOKEN \"\"", "TOKEN \"NEW-token_1\""));
        assert_eq!(find_define(&text, "SPOTIFY_REFRESH_TOKEN").unwrap().0, "NEW-token_1");
    }

    #[test]
    fn reads_the_callback() {
        assert_eq!(callback_result("/callback?code=AQD%2Fx&state=s1", "s1"), Some(Ok("AQD/x".into())));
        assert_eq!(callback_result("/callback?code=x&state=other", "s1"), Some(Err("state mismatch".into())));
        assert_eq!(callback_result("/callback?error=access_denied&state=s1", "s1"), Some(Err("access_denied".into())));
        assert_eq!(callback_result("/callback?state=s1", "s1"), Some(Err("Spotify sent no code".into())));
        assert_eq!(callback_result("/favicon.ico", "s1"), None);
    }

    /// Asks the login's local server for a page, as the browser does.
    fn browse(port: u16, target: &str) -> String {
        let mut conn = TcpStream::connect(("127.0.0.1", port)).unwrap();
        write!(conn, "GET {target} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: text/html\r\n\r\n").unwrap();
        let mut reply = String::new();
        conn.read_to_string(&mut reply).unwrap();
        reply
    }

    #[test]
    fn waits_for_the_browser_to_come_back() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();

        // The browser asks for the tab's icon too. Only the callback counts.
        let browser =
            std::thread::spawn(move || (browse(port, "/favicon.ico"), browse(port, "/callback?code=AQD%2Fx&state=s1")));
        assert_eq!(wait_for_code(&listener, "s1"), Ok("AQD/x".to_string()));
        let (icon, page) = browser.join().unwrap();
        assert!(icon.starts_with("HTTP/1.1 404 Not Found\r\n"), "{icon}");
        assert!(
            page.starts_with("HTTP/1.1 200 OK\r\n") && page.ends_with("<h2>Done. You can close this tab.</h2>"),
            "{page}"
        );

        let browser = std::thread::spawn(move || browse(port, "/callback?error=access_denied&state=s1"));
        assert_eq!(wait_for_code(&listener, "s1"), Err("Login failed: access_denied".to_string()));
        assert!(browser.join().unwrap().ends_with("<h2>Login failed: access_denied</h2>"));
    }

    /// Needs the internet, so it only runs when asked: `cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn spotify_refuses_a_made_up_login() {
        let refused = exchange_code("0123456789abcdef0123456789abcdef", "made-up", "made-up").unwrap_err();
        assert!(refused.contains("invalid_client"), "{refused}");
    }

    #[test]
    fn makes_random_states() {
        let (a, b) = (random_hex(16).unwrap(), random_hex(16).unwrap());
        assert_eq!(a.len(), 32);
        assert_ne!(a, b);
    }
}
