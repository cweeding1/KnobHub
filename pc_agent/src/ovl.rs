//! Overlapped (asynchronous) reads and writes on a Windows handle, and events
//! to wait on. They let a thread sleep until data arrives or another thread
//! has news for it, whichever comes first, with no polling.
use std::io;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{
    CloseHandle, ERROR_IO_INCOMPLETE, ERROR_IO_PENDING, GENERIC_READ, GENERIC_WRITE, HANDLE, WAIT_OBJECT_0,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, ReadFile, WriteFile, FILE_FLAG_OVERLAPPED, FILE_SHARE_NONE, OPEN_EXISTING,
};
use windows::Win32::System::Threading::{CreateEventW, SetEvent, WaitForMultipleObjects, WaitForSingleObject};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

/// A Windows event: one thread sets it, another waits for it.
pub struct Event(pub HANDLE);

// A handle is only a number; the kernel object behind it is thread safe.
unsafe impl Send for Event {}
unsafe impl Sync for Event {}

impl Event {
    /// An event that resets itself once a waiting thread has seen it.
    pub fn new() -> io::Result<Event> {
        Ok(Event(unsafe { CreateEventW(None, false, false, PCWSTR::null()) }?))
    }

    /// An event that stays set until the next overlapped operation resets it.
    fn manual() -> io::Result<Event> {
        Ok(Event(unsafe { CreateEventW(None, true, false, PCWSTR::null()) }?))
    }

    pub fn set(&self) {
        unsafe {
            let _ = SetEvent(self.0);
        }
    }
}

impl Drop for Event {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// Waits until one of the handles is signalled, for up to `timeout_ms`
/// (`u32::MAX` waits for ever). Returns which one, or None after the timeout.
pub fn wait_any(handles: &[HANDLE], timeout_ms: u32) -> Option<usize> {
    if handles.is_empty() {
        std::thread::sleep(std::time::Duration::from_millis(timeout_ms as u64));
        return None;
    }
    let result = unsafe { WaitForMultipleObjects(handles, false, timeout_ms) };
    let index = result.0.wrapping_sub(WAIT_OBJECT_0.0) as usize;
    (index < handles.len()).then_some(index)
}

/// A serial port or pipe opened for overlapped I/O.
pub struct OvFile {
    handle: HANDLE,
    // Boxed, so that they stay put while Windows holds pointers to them.
    read: Box<OVERLAPPED>,
    write: Box<OVERLAPPED>,
    buf: Box<[u8]>,
    read_event: Event,
    write_event: Event,
    reading: bool,
}

unsafe impl Send for OvFile {}

fn is(error: &windows::core::Error, code: windows::Win32::Foundation::WIN32_ERROR) -> bool {
    error.code() == code.to_hresult()
}

impl OvFile {
    pub fn open(path: &str) -> io::Result<OvFile> {
        let wide: Vec<u16> = path.encode_utf16().chain([0]).collect();
        let handle = unsafe {
            CreateFileW(
                PCWSTR(wide.as_ptr()),
                (GENERIC_READ | GENERIC_WRITE).0,
                FILE_SHARE_NONE,
                None,
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED,
                None,
            )
        }?;
        let (read_event, write_event) = match (Event::manual(), Event::manual()) {
            (Ok(r), Ok(w)) => (r, w),
            (Err(e), _) | (_, Err(e)) => {
                unsafe {
                    let _ = CloseHandle(handle);
                }
                return Err(e);
            }
        };
        let overlapped = |event: &Event| Box::new(OVERLAPPED { hEvent: event.0, ..Default::default() });
        Ok(OvFile {
            handle,
            read: overlapped(&read_event),
            write: overlapped(&write_event),
            buf: vec![0; 16 * 1024].into_boxed_slice(),
            read_event,
            write_event,
            reading: false,
        })
    }

    pub fn handle(&self) -> HANDLE {
        self.handle
    }

    /// Signalled when the read that `read()` left pending has finished.
    pub fn read_event(&self) -> HANDLE {
        self.read_event.0
    }

    /// Returns the bytes that have arrived. None means nothing has yet: a read
    /// is then pending, and `read_event()` is signalled when it finishes.
    pub fn read(&mut self) -> io::Result<Option<&[u8]>> {
        if !self.reading {
            let started = unsafe { ReadFile(self.handle, Some(&mut self.buf), None, Some(&mut *self.read)) };
            match started {
                Ok(()) => {}
                Err(e) if is(&e, ERROR_IO_PENDING) => {}
                Err(e) => return Err(e.into()),
            }
            self.reading = true;
        }
        let mut count = 0;
        match unsafe { GetOverlappedResult(self.handle, &*self.read, &mut count, false) } {
            Ok(()) => {
                self.reading = false;
                Ok(Some(&self.buf[..count as usize]))
            }
            Err(e) if is(&e, ERROR_IO_INCOMPLETE) => Ok(None),
            Err(e) => {
                self.reading = false;
                Err(e.into())
            }
        }
    }

    /// Writes all of `data`, giving up if a part of it takes longer than `timeout_ms`.
    pub fn write_all(&mut self, mut data: &[u8], timeout_ms: u32) -> io::Result<()> {
        while !data.is_empty() {
            match unsafe { WriteFile(self.handle, Some(data), None, Some(&mut *self.write)) } {
                Ok(()) => {}
                Err(e) if is(&e, ERROR_IO_PENDING) => {
                    if unsafe { WaitForSingleObject(self.write_event.0, timeout_ms) } != WAIT_OBJECT_0 {
                        self.cancel(false);
                        return Err(io::ErrorKind::TimedOut.into());
                    }
                }
                Err(e) => return Err(e.into()),
            }
            let mut count = 0;
            unsafe { GetOverlappedResult(self.handle, &*self.write, &mut count, false) }?;
            if count == 0 {
                return Err(io::ErrorKind::WriteZero.into());
            }
            data = &data[count as usize..];
        }
        Ok(())
    }

    /// Cancels the pending read or write, and waits until Windows has let go of its buffer.
    fn cancel(&mut self, read: bool) {
        let overlapped: *const OVERLAPPED = if read { &*self.read } else { &*self.write };
        let mut count = 0;
        unsafe {
            let _ = CancelIoEx(self.handle, Some(overlapped));
            let _ = GetOverlappedResult(self.handle, overlapped, &mut count, true);
        }
    }
}

impl Drop for OvFile {
    fn drop(&mut self) {
        if self.reading {
            self.cancel(true);
        }
        unsafe {
            let _ = CloseHandle(self.handle);
        }
    }
}
