//! A small HTTP and HTTPS client on WinHTTP, which is part of Windows.
use std::ffi::c_void;
use std::io;
use std::ptr::{null, null_mut};

use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Networking::WinHttp::{
    WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryDataAvailable,
    WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetTimeouts,
    WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_FLAG_SECURE, WINHTTP_OPEN_REQUEST_FLAGS, WINHTTP_QUERY_FLAG_NUMBER,
    WINHTTP_QUERY_STATUS_CODE,
};

const MAX_BODY: usize = 8 * 1024 * 1024;

struct Handle(*mut c_void);

impl Handle {
    fn new(handle: *mut c_void) -> io::Result<Handle> {
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(Handle(handle))
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            let _ = WinHttpCloseHandle(self.0);
        }
    }
}

pub struct Response {
    pub status: u32,
    pub body: Vec<u8>,
}

impl Response {
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

pub struct Client(Handle);

unsafe impl Send for Client {}

impl Client {
    pub fn new(timeout_ms: i32) -> io::Result<Client> {
        let access = WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY;
        let session =
            Handle::new(unsafe { WinHttpOpen(w!("KnobAgent/1.0"), access, PCWSTR::null(), PCWSTR::null(), 0) })?;
        unsafe { WinHttpSetTimeouts(session.0, timeout_ms, timeout_ms, timeout_ms, timeout_ms) }?;
        Ok(Client(session))
    }

    pub fn get(&self, url: &str) -> io::Result<Response> {
        self.request("GET", url, &[], &[])
    }

    /// Posts `fields` as a form, the way a browser would.
    pub fn post_form(&self, url: &str, headers: &[(&str, &str)], fields: &[(&str, &str)]) -> io::Result<Response> {
        let mut headers = headers.to_vec();
        headers.push(("Content-Type", "application/x-www-form-urlencoded"));
        self.request("POST", url, &headers, form(fields).as_bytes())
    }

    pub fn request(&self, method: &str, url: &str, headers: &[(&str, &str)], body: &[u8]) -> io::Result<Response> {
        let (secure, host, port, path) = split_url(url).ok_or(io::ErrorKind::InvalidInput)?;
        let headers: Vec<u16> = headers
            .iter()
            .map(|(name, value)| format!("{name}: {value}\r\n"))
            .collect::<String>()
            .encode_utf16()
            .collect();
        let flags = if secure { WINHTTP_FLAG_SECURE } else { WINHTTP_OPEN_REQUEST_FLAGS(0) };
        unsafe {
            let connection = Handle::new(WinHttpConnect(self.0 .0, &HSTRING::from(host), port, 0))?;
            let request = Handle::new(WinHttpOpenRequest(
                connection.0,
                &HSTRING::from(method),
                &HSTRING::from(path),
                PCWSTR::null(),
                PCWSTR::null(),
                null(),
                flags,
            ))?;
            WinHttpSendRequest(
                request.0,
                (!headers.is_empty()).then_some(&headers[..]),
                (!body.is_empty()).then_some(body.as_ptr() as *const c_void),
                body.len() as u32,
                body.len() as u32,
                0,
            )?;
            WinHttpReceiveResponse(request.0, null_mut())?;

            let (mut status, mut size) = (0u32, size_of::<u32>() as u32);
            let status_ptr = &mut status as *mut u32 as *mut c_void;
            let query = WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER;
            WinHttpQueryHeaders(request.0, query, PCWSTR::null(), Some(status_ptr), &mut size, null_mut())?;

            let mut body = Vec::new();
            loop {
                let mut available = 0;
                WinHttpQueryDataAvailable(request.0, &mut available)?;
                if available == 0 {
                    break;
                }
                let start = body.len();
                if start + available as usize > MAX_BODY {
                    return Err(io::Error::other("the response is too large"));
                }
                body.resize(start + available as usize, 0);
                let mut read = 0;
                WinHttpReadData(request.0, body[start..].as_mut_ptr() as *mut c_void, available, &mut read)?;
                body.truncate(start + read as usize);
                if read == 0 {
                    break;
                }
            }
            Ok(Response { status, body })
        }
    }
}

/// Splits a URL into (https?, host, port, path and query).
fn split_url(url: &str) -> Option<(bool, &str, u16, &str)> {
    let (secure, rest) = match url.strip_prefix("https://") {
        Some(rest) => (true, rest),
        None => (false, url.strip_prefix("http://")?),
    };
    let (authority, path) = match rest.find('/') {
        Some(at) => rest.split_at(at),
        None => (rest, "/"),
    };
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port)) => (host, port.parse().ok()?),
        None => (authority, if secure { 443 } else { 80 }),
    };
    (!host.is_empty()).then_some((secure, host, port, path))
}

/// Encodes one piece of a URL or form: everything but letters, digits and `-._~` as %XX.
pub fn percent_encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// `a=1&b=two%20words`, for a query string or a form body.
pub fn form(fields: &[(&str, &str)]) -> String {
    let pairs: Vec<String> =
        fields.iter().map(|(k, v)| format!("{}={}", percent_encode(k), percent_encode(v))).collect();
    pairs.join("&")
}

/// Decodes %XX and `+` in a piece of a query string.
pub fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = bytes.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(std::str::from_utf8(h).ok()?, 16).ok());
        match (bytes[i], hex) {
            (b'%', Some(byte)) => {
                out.push(byte);
                i += 2;
            }
            (b'+', _) => out.push(b' '),
            (byte, _) => out.push(byte),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_urls() {
        assert_eq!(
            split_url("https://discord.com/api/oauth2/token"),
            Some((true, "discord.com", 443, "/api/oauth2/token"))
        );
        assert_eq!(
            split_url("http://127.0.0.1:8085/data.json?x=1"),
            Some((false, "127.0.0.1", 8085, "/data.json?x=1"))
        );
        assert_eq!(split_url("http://example.com"), Some((false, "example.com", 80, "/")));
        assert_eq!(split_url("ftp://example.com"), None);
    }

    #[test]
    fn posts_a_form() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            let (mut request, mut buf) = (Vec::new(), [0u8; 4096]);
            // Until the whole form has arrived.
            while !request.ends_with(b"scope=a%20b") {
                let len = conn.read(&mut buf).unwrap();
                assert!(len > 0, "the request stopped early");
                request.extend_from_slice(&buf[..len]);
            }
            conn.write_all(b"HTTP/1.1 201 Created\r\nContent-Length: 11\r\nConnection: close\r\n\r\n{\"ok\":true}")
                .unwrap();
            String::from_utf8(request).unwrap()
        });

        let url = format!("http://127.0.0.1:{port}/api/token?x=1");
        let fields = [("code", "a/b"), ("scope", "a b")];
        let response = Client::new(5_000).unwrap().post_form(&url, &[("Authorization", "Basic abc")], &fields).unwrap();
        assert_eq!((response.status, response.text().as_str()), (201, "{\"ok\":true}"));

        let request = server.join().unwrap();
        assert!(request.starts_with("POST /api/token?x=1 HTTP/1.1\r\n"), "{request}");
        let parts = [
            "Authorization: Basic abc\r\n",
            "Content-Type: application/x-www-form-urlencoded\r\n",
            "Content-Length: 22\r\n",
            "\r\n\r\ncode=a%2Fb&scope=a%20b",
        ];
        for part in parts {
            assert!(request.contains(part), "{part:?} is missing from {request}");
        }
    }

    #[test]
    fn encodes_and_decodes() {
        assert_eq!(
            form(&[("redirect_uri", "http://127.0.0.1"), ("scope", "a b")]),
            "redirect_uri=http%3A%2F%2F127.0.0.1&scope=a%20b"
        );
        assert_eq!(percent_decode("a%20b+c%2Fd%zz"), "a b c/d%zz");
    }
}
