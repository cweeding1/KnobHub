//! Discord members' pictures, shrunk for the knob.
use std::collections::HashMap;
use std::f64::consts::PI;
use std::io::Cursor;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine;

use crate::http::Client;
use crate::ovl::Event;
use crate::warn;

/// Pixels across and down. Must match AVATAR_SIZE in firmware/KnobHub/src/services/pc_link.h.
pub const SIZE: usize = 32;

/// How long the HTTP client is kept after the last download.
const CLIENT_IDLE: Duration = Duration::from_secs(30);

/// A member's Discord id and the hash of their picture (None for a default picture).
pub type Key = (String, Option<String>);

/// Downloads avatars in the background, shrunk to SIZE and packed as base64
/// little-endian RGB565, ready to send to the knob.
pub struct Avatars {
    /// None while a picture is downloading, or if that failed.
    cache: Arc<Mutex<HashMap<Key, Option<Arc<str>>>>>,
    wanted: Sender<Key>,
}

impl Avatars {
    /// `wake` is set whenever a picture becomes ready.
    pub fn start(wake: Arc<Event>) -> Avatars {
        let cache = Arc::new(Mutex::new(HashMap::new()));
        let (wanted, queue) = mpsc::channel::<Key>();
        let shared = cache.clone();
        std::thread::spawn(move || {
            let mut client = None;
            loop {
                let key = match queue.recv_timeout(CLIENT_IDLE) {
                    Ok(key) => key,
                    Err(RecvTimeoutError::Timeout) => {
                        // Nobody new for a while. Let go of the HTTP client and its memory.
                        client = None;
                        continue;
                    }
                    Err(RecvTimeoutError::Disconnected) => return,
                };
                let fetched = match &client {
                    Some(client) => fetch(client, &key),
                    None => {
                        Client::new(10_000).map_err(|e| e.to_string()).and_then(|new| fetch(client.insert(new), &key))
                    }
                };
                match fetched {
                    Ok(px) => {
                        shared.lock().unwrap().insert(key, Some(px.into()));
                        wake.set();
                    }
                    Err(e) => warn!("agent", "avatar {} failed: {e}", key.0),
                }
            }
        });
        Avatars { cache, wanted }
    }

    /// The picture, once it has downloaded. The first call for one starts the download.
    pub fn get(&self, key: &Key) -> Option<Arc<str>> {
        let mut cache = self.cache.lock().unwrap();
        if let Some(px) = cache.get(key) {
            return px.clone();
        }
        cache.insert(key.clone(), None);
        let _ = self.wanted.send(key.clone());
        None
    }
}

fn url((user_id, avatar): &Key) -> String {
    match avatar {
        Some(hash) => format!("https://cdn.discordapp.com/avatars/{user_id}/{hash}.png?size=64"),
        // One of Discord's six default pictures, picked by the id.
        None => {
            format!("https://cdn.discordapp.com/embed/avatars/{}.png", (user_id.parse::<u64>().unwrap_or(0) >> 22) % 6)
        }
    }
}

fn fetch(client: &Client, key: &Key) -> Result<String, String> {
    let response = client.get(&url(key)).map_err(|e| e.to_string())?;
    if response.status != 200 {
        return Err(format!("HTTP {}", response.status));
    }
    let (width, height, rgb) = decode_png(&response.body).map_err(|e| e.to_string())?;
    Ok(base64::engine::general_purpose::STANDARD.encode(rgb565(&resize(&rgb, width, height, SIZE, SIZE))))
}

/// Decodes a PNG to 8-bit RGB. Any transparency is dropped.
fn decode_png(data: &[u8]) -> Result<(usize, usize, Vec<u8>), png::DecodingError> {
    let mut decoder = png::Decoder::new(Cursor::new(data));
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info()?;
    let mut buf = vec![0; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf)?;
    let channels = info.color_type.samples();
    let rgb = buf[..info.buffer_size()]
        .chunks_exact(channels)
        .flat_map(|px| if channels >= 3 { [px[0], px[1], px[2]] } else { [px[0]; 3] })
        .collect();
    Ok((info.width as usize, info.height as usize, rgb))
}

/// Packs 8-bit RGB as little-endian RGB565.
fn rgb565(rgb: &[u8]) -> Vec<u8> {
    rgb.as_chunks::<3>()
        .0
        .iter()
        .flat_map(|px| {
            (((px[0] as u16 & 0xF8) << 8) | ((px[1] as u16 & 0xFC) << 3) | (px[2] as u16 >> 3)).to_le_bytes()
        })
        .collect()
}

fn lanczos(x: f64) -> f64 {
    if x == 0.0 {
        1.0
    } else if x.abs() < 3.0 {
        3.0 * (PI * x).sin() * (PI * x / 3.0).sin() / (PI * PI * x * x)
    } else {
        0.0
    }
}

/// Resamples every row of an RGB image from `width` to `new_width` pixels with a Lanczos filter.
fn resample_rows(src: &[f32], width: usize, new_width: usize) -> Vec<f32> {
    let scale = width as f64 / new_width as f64;
    // When shrinking, the filter widens to cover every source pixel.
    let filter_scale = scale.max(1.0);
    let support = 3.0 * filter_scale;
    // For each new pixel: the first source pixel it draws on, and how much of each.
    let weights: Vec<(usize, Vec<f32>)> = (0..new_width)
        .map(|x| {
            let center = (x as f64 + 0.5) * scale;
            let first = (center - support).floor().max(0.0) as usize;
            let last = ((center + support).ceil() as usize).min(width);
            let raw: Vec<f64> = (first..last).map(|i| lanczos((i as f64 + 0.5 - center) / filter_scale)).collect();
            let sum: f64 = raw.iter().sum();
            (first, raw.iter().map(|w| (w / sum) as f32).collect())
        })
        .collect();
    let mut out = Vec::with_capacity(src.len() / width * new_width);
    for row in src.chunks_exact(width * 3) {
        for (first, weights) in &weights {
            let mut px = [0f32; 3];
            for (source, weight) in row[first * 3..].as_chunks::<3>().0.iter().zip(weights) {
                for c in 0..3 {
                    px[c] += source[c] * weight;
                }
            }
            out.extend_from_slice(&px);
        }
    }
    out
}

/// Swaps rows and columns.
fn transpose(src: &[f32], width: usize, height: usize) -> Vec<f32> {
    let mut out = Vec::with_capacity(src.len());
    for x in 0..width {
        for y in 0..height {
            out.extend_from_slice(&src[(y * width + x) * 3..][..3]);
        }
    }
    out
}

/// Resizes an 8-bit RGB image with a Lanczos filter.
fn resize(rgb: &[u8], width: usize, height: usize, new_width: usize, new_height: usize) -> Vec<u8> {
    let src: Vec<f32> = rgb.iter().map(|v| *v as f32).collect();
    let wide = resample_rows(&src, width, new_width);
    // The same again for the columns, with the image on its side.
    let tall = resample_rows(&transpose(&wide, new_width, height), height, new_height);
    transpose(&tall, new_height, new_width).iter().map(|v| v.round().clamp(0.0, 255.0) as u8).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_the_right_url() {
        assert_eq!(
            url(&("80351110224678912".into(), Some("abc".into()))),
            "https://cdn.discordapp.com/avatars/80351110224678912/abc.png?size=64"
        );
        assert_eq!(url(&("80351110224678912".into(), None)), "https://cdn.discordapp.com/embed/avatars/5.png");
    }

    #[test]
    fn packs_rgb565() {
        assert_eq!(
            rgb565(&[255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 255]),
            [0x00, 0xF8, 0xE0, 0x07, 0x1F, 0x00, 0xFF, 0xFF]
        );
    }

    #[test]
    fn resizing_keeps_flat_colour_and_averages_detail() {
        let flat: Vec<u8> = [10, 120, 250].repeat(64 * 64);
        assert_eq!(resize(&flat, 64, 64, 32, 32), [10, 120, 250].repeat(32 * 32));

        // Left half black, right half white.
        let halves: Vec<u8> = (0..64 * 64).flat_map(|i| [if i % 64 < 32 { 0u8 } else { 255 }; 3]).collect();
        let small = resize(&halves, 64, 64, 32, 32);
        assert_eq!(small.len(), 32 * 32 * 3);
        assert_eq!((small[0], small[31 * 3]), (0, 255));
        assert_eq!(&small[..32 * 3], &small[32 * 3..64 * 3]); // every row alike

        // Top half black, bottom half white.
        let halves: Vec<u8> = (0..64 * 64).flat_map(|i| [if i / 64 < 32 { 0u8 } else { 255 }; 3]).collect();
        let small = resize(&halves, 64, 64, 32, 32);
        assert_eq!((small[0], small[31 * 32 * 3]), (0, 255));

        // Stretching works too.
        assert_eq!(resize(&flat[..16 * 16 * 3], 16, 16, 32, 32), [10, 120, 250].repeat(32 * 32));
    }

    #[test]
    fn resizes_like_pillow() {
        // What Pillow's Lanczos filter, the usual yardstick, makes of the same picture at a few points.
        let pillow = [
            ((0, 0), [6, 1, 3]),
            ((5, 9), [128, 127, 103]),
            ((16, 16), [68, 83, 28]),
            ((31, 0), [183, 78, 249]),
            ((0, 31), [191, 62, 249]),
            ((31, 31), [112, 139, 3]),
            ((20, 3), [46, 145, 180]),
        ];
        let picture: Vec<u8> = (0..64usize * 64)
            .flat_map(|i| {
                let (x, y) = (i % 64, i / 64);
                [((x * 7 + y * 3) % 256) as u8, ((x * x + y) % 256) as u8, (((x ^ y) * 4) % 256) as u8]
            })
            .collect();
        let small = resize(&picture, 64, 64, 32, 32);
        for ((x, y), expected) in pillow {
            let px = &small[(y * 32 + x) * 3..][..3];
            for c in 0..3 {
                assert!((px[c] as i32 - expected[c]).abs() <= 1, "at ({x}, {y}): {px:?} vs {expected:?}");
            }
        }
    }

    /// Needs the internet, so it only runs when asked: `cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn downloads_a_default_picture() {
        let client = Client::new(10_000).unwrap();
        let px = fetch(&client, &("80351110224678912".into(), None)).unwrap();
        assert_eq!(base64::engine::general_purpose::STANDARD.decode(&px).unwrap().len(), SIZE * SIZE * 2);
    }

    #[test]
    fn decodes_a_png() {
        let mut data = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut data, 2, 1);
            encoder.set_color(png::ColorType::Rgba);
            encoder.write_header().unwrap().write_image_data(&[1, 2, 3, 255, 4, 5, 6, 0]).unwrap();
        }
        assert_eq!(decode_png(&data).unwrap(), (2, 1, vec![1, 2, 3, 4, 5, 6]));
        assert!(decode_png(b"not a png").is_err());
    }
}
