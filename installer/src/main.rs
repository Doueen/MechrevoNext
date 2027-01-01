#![windows_subsystem = "windows"]

//! Single-file installer for Mechrevo Next.
//!
//! The three workspace binaries are embedded at build time (see
//! `scripts/build-installer.ps1`). The installer writes them to
//! `C:\Program Files\MechrevoNext`, re-registers the `mmd` service through
//! `mmd.exe install`, adds the logon autostart entry and launches the tray app.
//!
//! Usage:
//!   MechrevoNext-Setup.exe              install / upgrade (UAC prompt)
//!   MechrevoNext-Setup.exe /uninstall   remove service + files
//!   MechrevoNext-Setup.exe /extract DIR write the three embedded binaries only

use std::ffi::OsString;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, HANDLE};

const DEST: &str = r"C:\Program Files\MechrevoNext";
const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_VALUE: &str = "MechrevoNext";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

static MMD: &[u8] = include_bytes!("../../target/release/mmd.exe");
static MMUI: &[u8] = include_bytes!("../../target/release/mmui.exe");
static MMCTL: &[u8] = include_bytes!("../../target/release/mmctl.exe");

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn message(text: &str, title: &str, error: bool) {
    use windows::Win32::UI::WindowsAndMessaging::{
        MessageBoxW, MB_ICONERROR, MB_ICONINFORMATION, MB_OK,
    };
    let t = wide(text);
    let c = wide(title);
    let flags = MB_OK
        | if error {
            MB_ICONERROR
        } else {
            MB_ICONINFORMATION
        };
    unsafe {
        let _ = MessageBoxW(None, PCWSTR(t.as_ptr()), PCWSTR(c.as_ptr()), flags);
    }
}

fn is_elevated() -> bool {
    use windows::Win32::Security::{
        GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY,
    };
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    unsafe {
        let mut tok = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut tok).is_err() {
            return false;
        }
        let mut elevation = TOKEN_ELEVATION::default();
        let mut ret = 0u32;
        let ok = GetTokenInformation(
            tok,
            TokenElevation,
            Some(&mut elevation as *mut _ as *mut _),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut ret,
        )
        .is_ok();
        let _ = CloseHandle(tok);
        ok && elevation.TokenIsElevated != 0
    }
}

fn relaunch_elevated() -> bool {
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let exe_w = wide(&exe.to_string_lossy());
    let params: Vec<String> = std::env::args().skip(1).collect();
    let params_w = wide(&params.join(" "));
    let verb = wide("runas");
    let res = unsafe {
        ShellExecuteW(
            None,
            PCWSTR(verb.as_ptr()),
            PCWSTR(exe_w.as_ptr()),
            PCWSTR(params_w.as_ptr()),
            None,
            SW_SHOWNORMAL,
        )
    };
    res.0 as isize > 32
}

fn utf16_name(buf: &[u16]) -> String {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len])
}

fn pids_in_dir(exe_name: &str, dir: &Path) -> Vec<u32> {
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };
    use windows::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
        PROCESS_QUERY_LIMITED_INFORMATION,
    };
    let mut out = Vec::new();
    let dir_lower = dir.to_string_lossy().to_lowercase();
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return out;
        };
        let mut pe = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        if Process32FirstW(snap, &mut pe).is_ok() {
            loop {
                let name = utf16_name(&pe.szExeFile);
                if name.eq_ignore_ascii_case(exe_name) && pe.th32ProcessID != std::process::id() {
                    if let Ok(h) = OpenProcess(
                        PROCESS_QUERY_LIMITED_INFORMATION,
                        false,
                        pe.th32ProcessID,
                    ) {
                        let mut buf = [0u16; 1024];
                        let mut len = buf.len() as u32;
                        if QueryFullProcessImageNameW(
                            h,
                            PROCESS_NAME_WIN32,
                            windows::core::PWSTR(buf.as_mut_ptr()),
                            &mut len,
                        )
                        .is_ok()
                        {
                            let path = String::from_utf16_lossy(&buf[..len as usize]);
                            if path.to_lowercase().starts_with(&dir_lower) {
                                out.push(pe.th32ProcessID);
                            }
                        }
                        let _ = CloseHandle(h);
                    }
                }
                if Process32NextW(snap, &mut pe).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
    }
    out
}

fn stop_processes_in_dir(exe_name: &str, dir: &Path) {
    use windows::Win32::System::Threading::{OpenProcess, TerminateProcess, PROCESS_TERMINATE};
    for pid in pids_in_dir(exe_name, dir) {
        unsafe {
            if let Ok(h) = OpenProcess(PROCESS_TERMINATE, false, pid) {
                let _ = TerminateProcess(h, 1);
                let _ = CloseHandle(h);
            }
        }
    }
    for _ in 0..15 {
        if pids_in_dir(exe_name, dir).is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

fn write_binary(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, bytes).map_err(|e| format!("write {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| format!("replace {}: {e}", path.display()))
}

fn reg_set_string(subkey: &str, value: &str, data: &str) -> Result<(), String> {
    use windows::Win32::System::Registry::{
        RegCloseKey, RegCreateKeyExW, RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_WRITE,
        REG_OPTION_NON_VOLATILE, REG_SZ,
    };
    let k = wide(subkey);
    let v = wide(value);
    let d = wide(data);
    unsafe {
        let mut hkey = HKEY::default();
        let open = RegCreateKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(k.as_ptr()),
            None,
            None,
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            None,
            &mut hkey,
            None,
        );
        if open.is_err() {
            return Err(format!("open HKCU\\{subkey}: {open:?}"));
        }
        let bytes = std::slice::from_raw_parts(d.as_ptr() as *const u8, d.len() * 2);
        let res = RegSetValueExW(hkey, PCWSTR(v.as_ptr()), None, REG_SZ, Some(bytes));
        let _ = RegCloseKey(hkey);
        if res.is_err() {
            Err(format!("set HKCU\\{subkey}\\{value}: {res:?}"))
        } else {
            Ok(())
        }
    }
}

fn reg_delete_value(subkey: &str, value: &str) {
    use windows::Win32::System::Registry::{
        RegCloseKey, RegDeleteValueW, RegOpenKeyExW, HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE,
    };
    let k = wide(subkey);
    let v = wide(value);
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(k.as_ptr()),
            None,
            KEY_SET_VALUE,
            &mut hkey,
        )
        .is_ok()
        {
            let _ = RegDeleteValueW(hkey, PCWSTR(v.as_ptr()));
            let _ = RegCloseKey(hkey);
        }
    }
}

fn run_hidden(exe: &Path, arg: &str) -> Result<std::process::ExitStatus, String> {
    Command::new(exe)
        .arg(arg)
        .creation_flags(CREATE_NO_WINDOW)
        .status()
        .map_err(|e| format!("{} {arg}: {e}", exe.display()))
}

fn install() -> Result<(), String> {
    let dest = PathBuf::from(DEST);
    std::fs::create_dir_all(&dest).map_err(|e| format!("create {}: {e}", dest.display()))?;

    stop_processes_in_dir("mmui.exe", &dest);
    stop_processes_in_dir("mmd.exe", &dest);

    let mmd = dest.join("mmd.exe");
    if mmd.exists() {
        // Best effort: remove the previous service definition before replacing
        // binaries. Missing service / old version failures are ignored.
        let _ = run_hidden(&mmd, "uninstall");
    }

    write_binary(&dest.join("mmd.exe"), MMD)?;
    write_binary(&dest.join("mmui.exe"), MMUI)?;
    write_binary(&dest.join("mmctl.exe"), MMCTL)?;

    let st = run_hidden(&mmd, "install")?;
    if !st.success() {
        return Err(format!("mmd install failed (exit {:?})", st.code()));
    }

    let tray = dest.join("mmui.exe");
    let run_val = format!("\"{}\" --minimized", tray.display());
    reg_set_string(RUN_KEY, RUN_VALUE, &run_val)?;

    Command::new(&tray)
        .arg("--minimized")
        .spawn()
        .map_err(|e| format!("start {}: {e}", tray.display()))?;
    Ok(())
}

fn uninstall() -> Result<(), String> {
    let dest = PathBuf::from(DEST);
    stop_processes_in_dir("mmui.exe", &dest);
    let mmd = dest.join("mmd.exe");
    if mmd.exists() {
        let _ = run_hidden(&mmd, "uninstall");
    }
    reg_delete_value(RUN_KEY, RUN_VALUE);
    stop_processes_in_dir("mmd.exe", &dest);
    if dest.exists() {
        std::fs::remove_dir_all(&dest).map_err(|e| format!("remove {}: {e}", dest.display()))?;
    }
    Ok(())
}

fn extract(dir: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    write_binary(&dir.join("mmd.exe"), MMD)?;
    write_binary(&dir.join("mmui.exe"), MMUI)?;
    write_binary(&dir.join("mmctl.exe"), MMCTL)?;
    Ok(())
}

fn main() {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let first = args
        .first()
        .map(|a| a.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let silent = args.iter().any(|a| {
        let s = a.to_string_lossy().to_lowercase();
        s == "/silent" || s == "--silent"
    });

    if first == "/extract" || first == "--extract" {
        let Some(dir) = args.get(1) else {
            std::process::exit(2);
        };
        std::process::exit(match extract(Path::new(dir)) {
            Ok(()) => 0,
            Err(_) => 1,
        });
    }

    let uninstalling = first == "/uninstall" || first == "--uninstall";
    if !is_elevated() {
        if !relaunch_elevated() {
            if !silent {
                message(
                    "需要管理员权限才能安装或卸载 Mechrevo Next。",
                    "Mechrevo Next 安装器",
                    true,
                );
            }
            std::process::exit(1);
        }
        return;
    }

    let result = if uninstalling { uninstall() } else { install() };
    match result {
        Ok(()) => {
            if !silent {
                if uninstalling {
                    message(
                        "已卸载 Mechrevo Next（服务、托盘程序和安装目录已移除）。",
                        "Mechrevo Next 安装器",
                        false,
                    );
                } else {
                    message(
                        "Mechrevo Next 已安装并启动。\n托盘图标会在登录后自动运行。",
                        "Mechrevo Next 安装器",
                        false,
                    );
                }
            }
        }
        Err(e) => {
            if !silent {
                message(
                    &format!("操作失败：\n{e}"),
                    "Mechrevo Next 安装器",
                    true,
                );
            }
            std::process::exit(1);
        }
    }
}
