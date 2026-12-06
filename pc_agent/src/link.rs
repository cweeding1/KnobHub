//! The serial connection to the knob, reopened whenever it drops.
use std::collections::HashMap;
use std::io;
use std::time::{Duration, Instant};

use base64::Engine;
use serde_json::{json, Value};
use windows::Win32::Devices::Communication::{
    GetCommState, SetCommState, SetCommTimeouts, COMMTIMEOUTS, DCB, NOPARITY, ONESTOPBIT,
};
use windows::Win32::Foundation::HANDLE;
use windows_registry::LOCAL_MACHINE;

use crate::ovl::{wait_any, OvFile};
use crate::{debug, info};

const KNOB_USB_ID: &str = "VID_303A&PID_1001"; // Espressif USB-Serial/JTAG
const RETRY_AFTER: Duration = Duration::from_secs(1);
const SHOT_TIMEOUT: Duration = Duration::from_secs(5);
const WRITE_TIMEOUT_MS: u32 = 1000;
const MAX_LINE: usize = 64 * 1024; // screenshot lines, the longest, are about 4 KB

/// The COM port the knob is on, if it's plugged in.
pub fn find_knob_port() -> Option<String> {
    // The USB key further down also remembers devices that are unplugged, so
    // check its port names against the ports that exist right now.
    let ports = LOCAL_MACHINE.open(r"HARDWARE\DEVICEMAP\SERIALCOMM").ok()?;
    let present: Vec<String> = ports.values().ok()?.filter_map(|(_, value)| String::try_from(value).ok()).collect();
    let usb = LOCAL_MACHINE.open(r"SYSTEM\CurrentControlSet\Enum\USB").ok()?;
    for device in usb.keys().ok()? {
        if !device.to_ascii_uppercase().starts_with(KNOB_USB_ID) {
            continue;
        }
        let Ok(instances) = usb.open(&device).and_then(|key| key.keys().map(|keys| keys.collect::<Vec<_>>())) else {
            continue;
        };
        for instance in instances {
            let port =
                usb.open(format!(r"{device}\{instance}\Device Parameters")).and_then(|key| key.get_string("PortName"));
            if let Ok(port) = port {
                if present.iter().any(|p| p.trim_end_matches('\0').eq_ignore_ascii_case(&port)) {
                    return Some(port);
                }
            }
        }
    }
    None
}

fn open_port(name: &str) -> io::Result<OvFile> {
    let port = OvFile::open(&format!(r"\\.\{name}"))?;
    let mut dcb = DCB { DCBlength: size_of::<DCB>() as u32, ..Default::default() };
    // A read finishes as soon as anything has arrived, so it can be waited on.
    let timeouts = COMMTIMEOUTS {
        ReadIntervalTimeout: u32::MAX,
        ReadTotalTimeoutMultiplier: u32::MAX,
        ReadTotalTimeoutConstant: 60_000,
        WriteTotalTimeoutMultiplier: 0,
        WriteTotalTimeoutConstant: WRITE_TIMEOUT_MS,
    };
    unsafe {
        GetCommState(port.handle(), &mut dcb)?;
        dcb.BaudRate = 115200;
        dcb.ByteSize = 8;
        dcb.Parity = NOPARITY;
        dcb.StopBits = ONESTOPBIT;
        // Binary mode and nothing else: no flow control, and DTR and RTS left
        // low. Toggling those two is how esptool resets the chip.
        dcb._bitfield = 1;
        SetCommState(port.handle(), &dcb)?;
        SetCommTimeouts(port.handle(), &timeouts)?;
    }
    Ok(port)
}

/// Puts a screenshot's chunks together. Each is one `shot` line from the knob.
#[derive(Default)]
pub struct ShotFrame {
    chunks: HashMap<u64, Vec<u8>>,
    damaged: bool,
}

impl ShotFrame {
    /// Takes the next line. Returns None while more are due; after the last
    /// one, the frame as (width, height, RGB565 bytes), or None inside if it
    /// arrived damaged or incomplete.
    pub fn add(&mut self, cmd: &Value) -> Option<Option<(u32, u32, Vec<u8>)>> {
        // A line can arrive with characters missing: the knob drops output
        // the PC is slow to take. That costs this screenshot. Read on to the
        // frame's last line all the same, so the rest of it isn't taken for
        // the next screenshot.
        let number = |key: &str| cmd[key].as_u64().filter(|n| *n <= 1 << 20);
        let px = cmd["px"].as_str().and_then(|px| base64::engine::general_purpose::STANDARD.decode(px).ok());
        let (Some(i), Some(n), Some(w), Some(h), Some(px)) = (number("i"), number("n"), number("w"), number("h"), px)
        else {
            self.damaged = true;
            return None;
        };
        self.chunks.insert(i, px);
        if i + 1 < n {
            return None;
        }
        let mut raw = Vec::with_capacity((w * h * 2) as usize);
        for k in 0..n {
            raw.extend_from_slice(self.chunks.get(&k).map_or(&[][..], |chunk| chunk));
        }
        let whole = !self.damaged && raw.len() as u64 == w * h * 2;
        Some(whole.then_some((w as u32, h as u32, raw)))
    }
}

/// Splits what the knob has sent into its commands. Other output (debug logs)
/// is ignored. An unfinished line stays in `buf` for next time.
pub fn take_commands(buf: &mut Vec<u8>) -> Vec<Value> {
    let mut out = Vec::new();
    let mut start = 0;
    while let Some(len) = buf[start..].iter().position(|b| *b == b'\n') {
        let line = buf[start..start + len].trim_ascii();
        if line.starts_with(b"{\"cmd\"") {
            if let Ok(cmd) = serde_json::from_slice(line) {
                out.push(cmd);
            }
        }
        start += len + 1;
    }
    buf.drain(..start);
    if buf.len() > MAX_LINE {
        buf.clear();
    }
    out
}

pub struct Link {
    port: Option<OvFile>,
    buf: Vec<u8>,
    last_try: Option<Instant>,
    fresh: bool,
    /// Commands read while capturing a screenshot.
    pending: Vec<Value>,
}

impl Default for Link {
    fn default() -> Self {
        Self::new()
    }
}

impl Link {
    pub fn new() -> Link {
        Link { port: None, buf: Vec::new(), last_try: None, fresh: false, pending: Vec::new() }
    }

    /// Whether the knob is connected. Looks for it again when it isn't, at most once a second.
    pub fn connected(&mut self) -> bool {
        if self.port.is_none() && self.last_try.is_none_or(|t| t.elapsed() >= RETRY_AFTER) {
            self.last_try = Some(Instant::now());
            if let Some(name) = find_knob_port() {
                // Opening fails while something else holds the port, e.g. a firmware upload.
                if let Ok(port) = open_port(&name) {
                    info!("agent", "connected to knob on {name}");
                    self.port = Some(port);
                    self.fresh = true;
                }
            }
        }
        self.port.is_some()
    }

    /// True once after each connection: the knob has nothing yet and needs everything sent.
    pub fn take_fresh(&mut self) -> bool {
        std::mem::take(&mut self.fresh)
    }

    fn drop_port(&mut self) {
        if self.port.take().is_some() {
            info!("agent", "knob disconnected");
        }
        self.buf.clear();
        self.pending.clear();
    }

    pub fn send(&mut self, msg: &Value) -> bool {
        if !self.connected() {
            return false;
        }
        let mut line = msg.to_string();
        debug!("agent", "> {line:.400}");
        line.push('\n');
        let sent = self.port.as_mut().is_some_and(|port| port.write_all(line.as_bytes(), 3 * WRITE_TIMEOUT_MS).is_ok());
        if !sent {
            self.drop_port();
        }
        sent
    }

    /// Signalled when the knob has sent something, while it's connected.
    pub fn read_event(&self) -> Option<HANDLE> {
        self.port.as_ref().map(|port| port.read_event())
    }

    fn read_commands(&mut self) -> Vec<Value> {
        while let Some(port) = self.port.as_mut() {
            match port.read() {
                Ok(Some(data)) if !data.is_empty() => self.buf.extend_from_slice(data),
                Ok(_) => break,
                Err(_) => self.drop_port(),
            }
        }
        take_commands(&mut self.buf)
    }

    /// Commands the knob has sent since the last call.
    pub fn commands(&mut self) -> Vec<Value> {
        if !self.connected() {
            return Vec::new();
        }
        let mut out = std::mem::take(&mut self.pending);
        out.extend(self.read_commands());
        for cmd in &out {
            debug!("agent", "< {:.200}", cmd.to_string());
        }
        out
    }

    /// Asks the knob for its screen. Returns (width, height, RGB565 bytes).
    pub fn capture(&mut self) -> Option<(u32, u32, Vec<u8>)> {
        if !self.send(&json!({"t": "shot"})) {
            return None;
        }
        let mut frame = ShotFrame::default();
        let deadline = Instant::now() + SHOT_TIMEOUT;
        loop {
            for cmd in self.read_commands() {
                if cmd["cmd"] != "shot" {
                    self.pending.push(cmd);
                } else if let Some(result) = frame.add(&cmd) {
                    return result;
                }
            }
            let left = deadline.saturating_duration_since(Instant::now());
            let event = self.read_event()?;
            if left.is_zero() {
                return None;
            }
            wait_any(&[event], left.as_millis() as u32);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_what_the_knob_sends_into_commands() {
        let mut buf = b"I (123) boot: a log line\r\n{\"cmd\":\"vol\",\"id\":\"master\",\"v\":40}\r\n{\"cmd\":\"mute\",\"id\":\"spot".to_vec();
        let commands = take_commands(&mut buf);
        assert_eq!(commands.len(), 1);
        assert_eq!((commands[0]["cmd"].as_str(), commands[0]["v"].as_u64()), (Some("vol"), Some(40)));
        assert_eq!(buf, b"{\"cmd\":\"mute\",\"id\":\"spot"); // the unfinished line waits

        buf.extend_from_slice(b"ify.exe\",\"m\":1}\n{\"cmd\":broken\n");
        let commands = take_commands(&mut buf);
        assert_eq!(commands.len(), 1); // the broken line is skipped
        assert_eq!(commands[0]["id"], "spotify.exe");
        assert!(buf.is_empty());

        let mut endless = vec![b'x'; MAX_LINE + 1];
        assert!(take_commands(&mut endless).is_empty() && endless.is_empty());
    }

    fn chunk(i: u64, n: u64, px: &[u8]) -> Value {
        json!({"cmd": "shot", "w": 2, "h": 2, "i": i, "n": n, "px": base64::engine::general_purpose::STANDARD.encode(px)})
    }

    #[test]
    fn puts_a_screenshot_together() {
        let mut frame = ShotFrame::default();
        assert_eq!(frame.add(&chunk(0, 2, &[1, 2, 3, 4])), None);
        assert_eq!(frame.add(&chunk(1, 2, &[5, 6, 7, 8])), Some(Some((2, 2, vec![1, 2, 3, 4, 5, 6, 7, 8]))));
    }

    #[test]
    fn gives_up_on_a_damaged_screenshot() {
        // A chunk never arrived.
        assert_eq!(ShotFrame::default().add(&chunk(1, 2, &[5, 6, 7, 8])), Some(None));

        // A chunk lost a character on the way.
        let mut frame = ShotFrame::default();
        let mut bad = chunk(0, 2, &[1, 2, 3, 4]);
        bad["px"] = json!("AQIDB");
        assert_eq!(frame.add(&bad), None);
        assert_eq!(frame.add(&chunk(1, 2, &[5, 6, 7, 8])), Some(None));

        // A chunk lost a field, or has a number where the picture should be.
        for field in ["i", "n", "w", "h", "px"] {
            let mut frame = ShotFrame::default();
            let mut bad = chunk(0, 2, &[1, 2, 3, 4]);
            bad[field] = json!("x");
            assert_eq!(frame.add(&bad), None);
            assert_eq!(frame.add(&chunk(1, 2, &[5, 6, 7, 8])), Some(None), "{field}");
        }

        // A chunk came out short.
        let mut frame = ShotFrame::default();
        assert_eq!(frame.add(&chunk(0, 2, &[1, 2, 3])), None);
        assert_eq!(frame.add(&chunk(1, 2, &[5, 6, 7, 8])), Some(None));
    }
}
