//! Single-instance guard and foreground helpers that never focus another app.

use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Threading::{CreateMutexW, OpenMutexW};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindowThreadProcessId, SetForegroundWindow, ShowWindow, SW_RESTORE, SW_SHOW,
};

pub struct SingleInstanceGuard(HANDLE);
impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

pub fn acquire_single_instance() -> Option<SingleInstanceGuard> {
    unsafe {
        const MUTEX_SYNCHRONIZE: windows::Win32::System::Threading::SYNCHRONIZATION_ACCESS_RIGHTS =
            windows::Win32::System::Threading::SYNCHRONIZATION_ACCESS_RIGHTS(0x00100000);
        let mutex_name: Vec<u16> = std::env::var("MMUI_INSTANCE_MUTEX")
            .unwrap_or_else(|_| "Local\\MechrevoNextMmuiMutex".into())
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let mutex_name = PCWSTR(mutex_name.as_ptr());
        if let Ok(h) = OpenMutexW(MUTEX_SYNCHRONIZE, false, mutex_name) {
            let _ = CloseHandle(h);
            return None;
        }
        let h = CreateMutexW(None, true, mutex_name).ok()?;
        if h.0.is_null() {
            return None;
        }
        Some(SingleInstanceGuard(h))
    }
}

fn mmui_pids() -> Vec<u32> {
    unsafe {
        let mut out = Vec::new();
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return out };
        let mut pe = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        if Process32FirstW(snap, &mut pe).is_ok() {
            loop {
                let name: Vec<u16> = pe.szExeFile.iter().copied().take_while(|&c| c != 0).collect();
                if String::from_utf16_lossy(&name).eq_ignore_ascii_case("mmui.exe") {
                    out.push(pe.th32ProcessID);
                }
                if Process32NextW(snap, &mut pe).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
        out
    }
}

fn foreground_for_pids(pids: &[u32]) -> bool {
    unsafe {
        unsafe extern "system" fn cb(hwnd: HWND, lparam: LPARAM) -> windows::core::BOOL {
            let ctx = &mut *(lparam.0 as *mut (Vec<u32>, HWND));
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if ctx.0.contains(&pid) {
                let mut title = [0u16; 64];
                let n = windows::Win32::UI::WindowsAndMessaging::GetWindowTextW(hwnd, &mut title);
                if n > 0 && String::from_utf16_lossy(&title[..n as usize]) == "Mechrevo Next" {
                    ctx.1 = hwnd;
                    return windows::core::BOOL(0);
                }
            }
            windows::core::BOOL(1)
        }
        let mut ctx = (pids.to_vec(), HWND::default());
        let _ = EnumWindows(Some(cb), LPARAM(&mut ctx as *mut _ as isize));
        let found = ctx.1;
        if !found.0.is_null() {
            let _ = ShowWindow(found, SW_RESTORE);
            let _ = ShowWindow(found, SW_SHOW);
            let _ = SetForegroundWindow(found);
            return true;
        }
        false
    }
}

pub fn focus_own_window() {
    let my_pid = unsafe { windows::Win32::System::Threading::GetCurrentProcessId() };
    let _ = foreground_for_pids(&[my_pid]);
}

pub fn focus_existing_instance() {
    let my_pid = unsafe { windows::Win32::System::Threading::GetCurrentProcessId() };
    let pids: Vec<u32> = mmui_pids().into_iter().filter(|&p| p != my_pid).collect();
    let _ = foreground_for_pids(&pids);
}
