//! A small file log. Each line looks like
//! `2026-12-05 22:19:11,980 agent INFO connected to knob on COM3`.
use std::fmt::Arguments;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Foundation::SYSTEMTIME;
use windows::Win32::System::SystemInformation::GetLocalTime;

static FILE: OnceLock<Mutex<File>> = OnceLock::new();
static DEBUG: AtomicBool = AtomicBool::new(false);

/// Starts logging to `path`. With `debug`, `debug!` lines are written too.
pub fn init(path: &Path, debug: bool) {
    DEBUG.store(debug, Ordering::Relaxed);
    if let Ok(file) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = FILE.set(Mutex::new(file));
    }
}

pub fn debug_enabled() -> bool {
    DEBUG.load(Ordering::Relaxed)
}

pub fn local_time() -> SYSTEMTIME {
    unsafe { GetLocalTime() }
}

pub fn write(source: &str, level: &str, message: Arguments) {
    let Some(file) = FILE.get() else { return };
    let t = local_time();
    let line = format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02},{:03} {source} {level} {message}\n",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond, t.wMilliseconds
    );
    if let Ok(mut file) = file.lock() {
        let _ = file.write_all(line.as_bytes());
    }
}

/// `info!("agent", "connected to knob on {port}")`
#[macro_export]
macro_rules! info {
    ($source:expr, $($arg:tt)*) => { $crate::log::write($source, "INFO", format_args!($($arg)*)) };
}

#[macro_export]
macro_rules! warn {
    ($source:expr, $($arg:tt)*) => { $crate::log::write($source, "WARNING", format_args!($($arg)*)) };
}

#[macro_export]
macro_rules! error {
    ($source:expr, $($arg:tt)*) => { $crate::log::write($source, "ERROR", format_args!($($arg)*)) };
}

/// Written only when the agent runs with KNOBHUB_DEBUG set.
#[macro_export]
macro_rules! debug {
    ($source:expr, $($arg:tt)*) => {
        if $crate::log::debug_enabled() {
            $crate::log::write($source, "DEBUG", format_args!($($arg)*))
        }
    };
}
