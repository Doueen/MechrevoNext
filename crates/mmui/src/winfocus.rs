//! Bring the main Slint window back to the foreground when the tray icon is
//! clicked while the window is hidden behind other windows.

use windows::core::w;
use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, SetForegroundWindow, ShowWindow, SW_SHOW};

pub fn focus_main_window() {
    unsafe {
        if let Ok(h) = FindWindowW(None, w!("Mechrevo Next")) {
            if !h.0.is_null() {
                let _ = ShowWindow(h, SW_SHOW);
                let _ = SetForegroundWindow(h);
            }
        }
    }
}
