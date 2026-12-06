//! Screenshots of the knob's screen, for `knobhub screenshot`.
use std::fs::File;
use std::io::{self, BufWriter, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::time::Duration;

use crate::ovl::Event;
use crate::warn;

pub const PORT: u16 = 47800;
/// How long the requester waits for the agent's answer.
pub const REPLY_TIMEOUT: Duration = Duration::from_secs(15);

/// A request from `knobhub screenshot`: the name to save under, and where to send the answer.
pub struct Request {
    pub name: String,
    pub reply: Sender<String>,
}

/// Starts taking screenshot requests on localhost. The agent's main loop does
/// the capture, since it owns the serial port; `wake` tells it there's one.
pub fn start(wake: Arc<Event>) -> Receiver<Request> {
    let (requests, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let listener = match TcpListener::bind(("127.0.0.1", PORT)) {
            Ok(listener) => listener,
            Err(e) => return warn!("agent", "screenshots unavailable: {e}"),
        };
        for mut conn in listener.incoming().flatten() {
            let _ = conn.set_read_timeout(Some(Duration::from_secs(2)));
            let mut buf = [0u8; 256];
            let Ok(len) = conn.read(&mut buf) else { continue };
            let (reply, answer) = mpsc::channel();
            let name = String::from_utf8_lossy(&buf[..len]).trim().to_string();
            if requests.send(Request { name, reply }).is_err() {
                return;
            }
            wake.set();
            if let Ok(answer) = answer.recv_timeout(REPLY_TIMEOUT) {
                let _ = conn.write_all(answer.as_bytes());
            }
        }
    });
    receiver
}

/// A frame as 8-bit RGBA, transparent outside the round screen.
fn to_rgba(width: u32, height: u32, rgb565: &[u8]) -> Vec<u8> {
    let (w, h) = (width as f64, height as f64);
    let mut rgba = Vec::with_capacity(rgb565.len() * 2);
    for (i, px) in rgb565.as_chunks::<2>().0.iter().enumerate() {
        let (x, y) = ((i as u32 % width) as f64, (i as u32 / width) as f64);
        let (dx, dy) = (x + 0.5 - w / 2.0, y + 0.5 - h / 2.0);
        if dx * dx + dy * dy > (w / 2.0) * (w / 2.0) {
            rgba.extend_from_slice(&[0, 0, 0, 0]);
            continue;
        }
        let p = u16::from_le_bytes(*px) as u32;
        rgba.extend_from_slice(&[
            ((p >> 11) * 255 / 31) as u8,
            ((p >> 5 & 63) * 255 / 63) as u8,
            ((p & 31) * 255 / 31) as u8,
            255,
        ]);
    }
    rgba
}

/// The file name to save under: `name` without anything but letters, digits,
/// `_` and `-`, or the date and time if that leaves nothing.
fn file_name(name: &str) -> String {
    let name: String = name.chars().filter(|c| c.is_alphanumeric() || *c == '_' || *c == '-').collect();
    if !name.is_empty() {
        return name;
    }
    let t = crate::log::local_time();
    format!("knob-{:04}{:02}{:02}-{:02}{:02}{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond)
}

/// Saves a frame (RGB565, little-endian, top row first) as a round PNG in `dir`.
pub fn save(dir: &Path, width: u32, height: u32, rgb565: &[u8], name: &str) -> io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let path = dir.join(format!("{}.png", file_name(name)));
    let mut encoder = png::Encoder::new(BufWriter::new(File::create(&path)?), width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.write_header()?.write_image_data(&to_rgba(width, height, rgb565))?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleans_file_names() {
        assert_eq!(file_name("music"), "music");
        assert_eq!(file_name("../my shot!.png"), "myshotpng");
        assert!(file_name("../").starts_with("knob-20"));
    }

    #[test]
    fn converts_colours_and_rounds_the_corners() {
        // 4x4, all white: the corners fall outside the circle.
        let rgba = to_rgba(4, 4, &[0xFF; 32]);
        assert_eq!(&rgba[..4], &[0, 0, 0, 0]);
        assert_eq!(&rgba[5 * 4..6 * 4], &[255, 255, 255, 255]);
        // Pure red, green and blue in RGB565.
        let rgba = to_rgba(1, 3, &[0x00, 0xF8, 0xE0, 0x07, 0x1F, 0x00]);
        assert_eq!(&rgba[4..8], &[0, 255, 0, 255]);
    }
}
