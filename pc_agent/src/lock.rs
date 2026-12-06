//! Whether the PC is locked, for the knob to hide what it shows.
use std::sync::atomic::{AtomicBool, Ordering};

use windows::core::w;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::RemoteDesktop::{WTSRegisterSessionNotification, NOTIFY_FOR_THIS_SESSION};
use windows::Win32::System::StationsAndDesktops::{
    CloseDesktop, OpenInputDesktop, SwitchDesktop, DESKTOP_CONTROL_FLAGS, DESKTOP_SWITCHDESKTOP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, RegisterClassW, MSG, WINDOW_EX_STYLE, WINDOW_STYLE,
    WM_WTSSESSION_CHANGE, WNDCLASSW, WTS_SESSION_LOCK, WTS_SESSION_UNLOCK,
};

use crate::{info, warn};

// The agent starts at login, so unlocked.
static LOCKED: AtomicBool = AtomicBool::new(false);

/// Starts following Windows' lock and unlock events, from a hidden window on
/// its own thread. They fire as soon as the clock screen appears, before the
/// password prompt.
pub fn start() {
    std::thread::spawn(|| unsafe {
        let instance = GetModuleHandleW(None).unwrap_or_default().into();
        let class = w!("KnobAgentLockWatcher");
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            hInstance: instance,
            lpszClassName: class,
            ..Default::default()
        });
        let window = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            w!(""),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            None,
            None,
            Some(instance),
            None,
        );
        let registered = window.and_then(|window| WTSRegisterSessionNotification(window, NOTIFY_FOR_THIS_SESSION));
        if let Err(e) = registered {
            warn!("agent", "can't follow lock and unlock: {e}");
            return;
        }
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            DispatchMessageW(&msg);
        }
    });
}

unsafe extern "system" fn window_proc(window: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let event = wparam.0 as u32;
    if msg == WM_WTSSESSION_CHANGE && (event == WTS_SESSION_LOCK || event == WTS_SESSION_UNLOCK) {
        let locked = event == WTS_SESSION_LOCK;
        LOCKED.store(locked, Ordering::Relaxed);
        info!("agent", "PC {}", if locked { "locked" } else { "unlocked" });
        return LRESULT(0);
    }
    DefWindowProcW(window, msg, wparam, lparam)
}

/// True while the password prompt is up: the input desktop can't be switched to then.
fn password_prompt_up() -> bool {
    unsafe {
        let Ok(desktop) = OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_SWITCHDESKTOP) else { return true };
        let switched = SwitchDesktop(desktop).is_ok();
        let _ = CloseDesktop(desktop);
        !switched
    }
}

pub fn is_locked() -> bool {
    LOCKED.load(Ordering::Relaxed) || password_prompt_up()
}
