//! CPU and GPU temperatures, from LibreHardwareMonitor's web server if it's running.
use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::Value;

const PORT: u16 = 8085;
const REQUEST: &[u8] = b"GET /data.json HTTP/1.1\r\nHost: localhost:8085\r\nConnection: close\r\n\r\n";
const TIMEOUT: Duration = Duration::from_millis(300);
const MAX_REPLY: usize = 4 * 1024 * 1024;
const EVERY: Duration = Duration::from_secs(1);
/// How often to look for LibreHardwareMonitor while it isn't answering.
const RETRY_EVERY: Duration = Duration::from_secs(15);

/// The latest (CPU, GPU) temperatures in °C. Each is None when unknown.
#[derive(Clone)]
pub struct Temps(Arc<Mutex<(Option<f64>, Option<f64>)>>);

impl Temps {
    pub fn get(&self) -> (Option<f64>, Option<f64>) {
        *self.0.lock().unwrap()
    }
}

/// Starts reading the temperatures on their own thread, so that a slow or
/// absent LibreHardwareMonitor never holds up the knob.
pub fn start() -> Temps {
    let temps = Temps(Arc::new(Mutex::new((None, None))));
    let latest = temps.clone();
    std::thread::spawn(move || loop {
        let reading = fetch(SocketAddr::from((Ipv4Addr::LOCALHOST, PORT)));
        *latest.0.lock().unwrap() = reading.as_ref().map(pick).unwrap_or((None, None));
        std::thread::sleep(if reading.is_some() { EVERY } else { RETRY_EVERY });
    });
    temps
}

/// Fetches LibreHardwareMonitor's sensor tree. It's asked every second, so
/// this is a bare socket: Windows' HTTP client would hold a megabyte for it.
fn fetch(server: SocketAddr) -> Option<Value> {
    let mut conn = TcpStream::connect_timeout(&server, TIMEOUT).ok()?;
    conn.set_read_timeout(Some(TIMEOUT)).ok()?;
    conn.set_write_timeout(Some(TIMEOUT)).ok()?;
    conn.write_all(REQUEST).ok()?;
    let mut reply = Vec::new();
    let mut buf = [0u8; 16 * 1024];
    // Until the server hangs up, or stops sending. What arrived is checked below.
    while reply.len() < MAX_REPLY {
        match conn.read(&mut buf) {
            Ok(len) if len > 0 => reply.extend_from_slice(&buf[..len]),
            _ => break,
        }
    }
    serde_json::from_slice(&body(&reply)?).ok()
}

/// The body of an HTTP reply, if it's a "200 OK".
fn body(reply: &[u8]) -> Option<Vec<u8>> {
    let end = reply.windows(4).position(|window| window == b"\r\n\r\n")?;
    let head = std::str::from_utf8(&reply[..end]).ok()?.to_ascii_lowercase();
    let mut body = &reply[end + 4..];
    if head.split(' ').nth(1) != Some("200") {
        return None;
    }
    if !head.lines().any(|line| line.starts_with("transfer-encoding:") && line.contains("chunked")) {
        return Some(body.to_vec());
    }
    // Chunked: pieces, each after a line giving its length in hex. A zero ends it.
    let mut whole = Vec::new();
    loop {
        let line = body.windows(2).position(|window| window == b"\r\n")?;
        let size = std::str::from_utf8(&body[..line]).ok()?.split(';').next()?.trim();
        let len = usize::from_str_radix(size, 16).ok()?;
        if len == 0 {
            return Some(whole);
        }
        let chunk = body.get(line + 2..line + 2 + len)?;
        whole.extend_from_slice(chunk);
        body = body.get(line + 2 + len + 2..)?;
    }
}

/// A sensor's reading, from text such as "45,5 °C".
fn degrees(text: &str) -> Option<f64> {
    let text = text.trim_start();
    let len = text
        .char_indices()
        .find(|(i, c)| !(c.is_ascii_digit() || ".,".contains(*c) || (*i == 0 && *c == '-')))
        .map_or(text.len(), |(i, _)| i);
    text[..len].replace(',', ".").parse().ok()
}

/// Picks the CPU package and GPU core temperatures out of LibreHardwareMonitor's sensor tree.
fn pick(root: &Value) -> (Option<f64>, Option<f64>) {
    let (mut cpu, mut gpu) = (None, None);
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        stack.extend(node["Children"].as_array().into_iter().flatten());
        let sensor = node["SensorId"].as_str().unwrap_or("");
        if !sensor.contains("/temperature/") {
            continue;
        }
        let Some(value) = degrees(node["Value"].as_str().unwrap_or("")) else { continue };
        let text = node["Text"].as_str().unwrap_or("");
        // Prefer the headline sensor; otherwise take the first one seen.
        if sensor.starts_with("/intelcpu/") || sensor.starts_with("/amdcpu/") {
            if text == "CPU Package" || text == "Core (Tctl/Tdie)" || cpu.is_none() {
                cpu = Some(value);
            }
        } else if sensor.starts_with("/gpu") && (text == "GPU Core" || gpu.is_none()) {
            gpu = Some(value);
        }
    }
    (cpu, gpu)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::net::TcpListener;

    #[test]
    fn reads_degrees() {
        assert_eq!(degrees("45,5 °C"), Some(45.5));
        assert_eq!(degrees(" -3.0 °C"), Some(-3.0));
        assert_eq!(degrees("n/a"), None);
    }

    #[test]
    fn picks_the_headline_sensors() {
        let tree = json!({"Children": [{"Children": [
            {"SensorId": "/amdcpu/0/temperature/2", "Text": "Core (Tctl/Tdie)", "Value": "61,3 °C"},
            {"SensorId": "/amdcpu/0/temperature/3", "Text": "CCD1", "Value": "50,0 °C"},
            {"SensorId": "/amdcpu/0/load/0", "Text": "CPU Total", "Value": "12,0 %"},
            {"SensorId": "/gpu-nvidia/0/temperature/0", "Text": "GPU Core", "Value": "48,0 °C"},
            {"SensorId": "/gpu-nvidia/0/temperature/1", "Text": "GPU Hot Spot", "Value": "57,0 °C"},
        ]}]});
        assert_eq!(pick(&tree), (Some(61.3), Some(48.0)));
        assert_eq!(pick(&json!({})), (None, None));
    }

    #[test]
    fn takes_the_body_out_of_a_reply() {
        assert_eq!(body(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}").as_deref(), Some(&b"{}"[..]));
        let chunked =
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4\r\n{\"a\"\r\nA;x=y\r\n: \"0123\" }\r\n0\r\n\r\n";
        assert_eq!(body(chunked).as_deref(), Some(&b"{\"a\": \"0123\" }"[..]));
        assert_eq!(body(b"HTTP/1.1 401 Unauthorized\r\n\r\n{}"), None);
        assert_eq!(body(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4\r\n{\"a"), None); // cut short
        assert_eq!(body(b"HTTP/1.1 200 OK\r\nContent-Le"), None);
        assert_eq!(body(b""), None);
    }

    /// Serves one canned reply, as LibreHardwareMonitor would, and returns where.
    fn serve(reply: &'static [u8], hang_up: bool) -> SocketAddr {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let at = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            let mut request = [0u8; 1024];
            let len = conn.read(&mut request).unwrap();
            assert!(request[..len].starts_with(b"GET /data.json HTTP/1.1\r\n"));
            conn.write_all(reply).unwrap();
            if !hang_up {
                std::thread::sleep(Duration::from_secs(2));
            }
        });
        at
    }

    #[test]
    fn asks_a_server_for_the_sensors() {
        let sensors =
            r#"{"Children":[{"SensorId":"/intelcpu/0/temperature/0","Text":"CPU Package","Value":"52,0 °C"}]}"#;
        let reply = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{sensors}",
            sensors.len()
        );
        let reply: &'static str = reply.leak();
        assert_eq!(fetch(serve(reply.as_bytes(), true)).as_ref().map(pick), Some((Some(52.0), None)));
        // A server that keeps the connection open is given up on, but what it sent counts.
        assert_eq!(fetch(serve(reply.as_bytes(), false)).as_ref().map(pick), Some((Some(52.0), None)));
        assert_eq!(fetch(serve(b"HTTP/1.1 503 Service Unavailable\r\n\r\n", true)), None);
        // Nothing listening there.
        let free = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap().local_addr().unwrap();
        assert_eq!(fetch(free), None);
    }
}
