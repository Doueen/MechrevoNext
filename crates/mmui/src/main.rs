#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use slint::ComponentHandle;

slint::include_modules!();

#[cfg(windows)]
mod winfocus;

const DAEMON: &str = "127.0.0.1:47321";

fn rpc(req: Value) -> Value {
    struct Client {
        sock: Option<(TcpStream, BufReader<TcpStream>)>,
    }
    impl Client {
        fn connect(&mut self) -> std::io::Result<()> {
            let s = TcpStream::connect(DAEMON)?;
            s.set_read_timeout(Some(Duration::from_secs(6)))?;
            s.set_write_timeout(Some(Duration::from_secs(6)))?;
            let r = BufReader::new(s.try_clone()?);
            self.sock = Some((s, r));
            Ok(())
        }
        fn send(&mut self, req: &Value) -> std::io::Result<Value> {
            if self.sock.is_none() {
                self.connect()?;
            }
            let mut last_err = None;
            for _ in 0..2 {
                let res = (|| {
                    let (w, r) = self.sock.as_mut().unwrap();
                    w.write_all(format!("{req}\n").as_bytes())?;
                    w.flush()?;
                    let mut line = String::new();
                    let n = r.read_line(&mut line)?;
                    if n == 0 {
                        return Err(std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "closed"));
                    }
                    Ok(serde_json::from_str(&line).unwrap_or_else(
                        |_| json!({"ok": false, "error": "invalid reply from daemon"}),
                    ))
                })();
                match res {
                    Ok(v) => return Ok(v),
                    Err(e) => {
                        last_err = Some(e);
                        self.sock = None;
                        self.connect()?;
                    }
                }
            }
            Err(last_err.unwrap_or_else(|| std::io::Error::other("rpc failed")))
        }
    }
    thread_local! {
        static CLIENT: std::cell::RefCell<Client> = const { std::cell::RefCell::new(Client { sock: None }) };
    }
    CLIENT.with(|c| {
        c.borrow_mut()
            .send(&req)
            .unwrap_or_else(|e| json!({"ok": false, "error": format!("daemon unreachable: {e}")}))
    })
}

fn thousands(v: u64) -> String {
    let s = v.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn apply_state(ui: &App, v: &Value) {
    let ok = v.get("ok").and_then(|x| x.as_bool()) == Some(true);
    // A failed `set` from mmd may still include the post-write snapshot; apply
    // hardware fields when present so switches roll back to real device state.
    let has_snapshot = v.get("mem_total_mb").is_some() || v.get("perf_mode").is_some();
    if !ok && !has_snapshot {
        ui.set_status_err(true);
        ui.set_status_text(
            format!("守护进程未响应：{}", v.get("error").and_then(|x| x.as_str()).unwrap_or("未知"))
                .into(),
        );
        return;
    }
    if !ok {
        ui.set_status_err(true);
        ui.set_status_text(
            format!("设置未生效（已回读实际状态）：{}", v.get("error").and_then(|x| x.as_str()).unwrap_or("未知"))
                .into(),
        );
    }

    let ac = v.get("ac_online").and_then(|x| x.as_bool()).unwrap_or(false);
    let pct = v.get("battery_pct").and_then(|x| x.as_u64()).unwrap_or(0);
    ui.set_ac_online(ac);
    ui.set_ac_text(format!("{pct}% · {}", if ac { "AC" } else { "电池" }).into());
    ui.set_power_text(format!(
        "{pct}% · {}",
        if ac { "充电器已连接" } else { "正在使用电池" }
    )
    .into());
    ui.set_battery_pct_text(format!("{pct}%").into());

    let wmi_ok = v.get("wmi_ver").map(|x| !x.is_null()).unwrap_or(false);
    ui.set_wmi_ok(wmi_ok);
    ui.set_wmi_text(if wmi_ok { "固件接口正常" } else { "固件接口离线" }.into());

    if let Some(m) = v.get("perf_mode").and_then(|x| x.as_u64()) {
        ui.set_perf_mode(m as i32);
    }
    let mode_desc = match v.get("perf_mode").and_then(|x| x.as_u64()) {
        Some(1) => "标准模式 · 平衡性能、功耗与风扇噪音",
        Some(2) => "高性能模式 · 提升功耗上限，风扇转速更高",
        _ => "读取固件当前档位",
    };
    ui.set_mode_desc(mode_desc.into());

    let fans = v.get("fans").and_then(|x| x.as_array());
    let fan_text = |i: usize| -> String {
        fans.and_then(|a| a.get(i))
            .and_then(|x| x.as_u64())
            .map(|r| format!("{} RPM", thousands(r)))
            .unwrap_or_else(|| "未知".into())
    };
    ui.set_fan1_text(fan_text(0).into());
    ui.set_fan2_text(fan_text(1).into());
    let fan_num = |i: usize| -> String {
        fans.and_then(|a| a.get(i))
            .and_then(|x| x.as_u64())
            .map(thousands)
            .unwrap_or_else(|| "—".into())
    };
    ui.set_fan1_num(fan_num(0).into());
    ui.set_fan2_num(fan_num(1).into());

    ui.set_temp_text(
        match v.get("thermal_c").and_then(|x| x.as_f64()) {
            Some(t) => format!("{t:.1}"),
            None => "—".into(),
        }
        .into(),
    );
    ui.set_temp_unit(if v.get("thermal_c").and_then(|x| x.as_f64()).is_some() { "°C" } else { "" }.into());
    ui.set_cpu_text(
        match v.get("cpu_pct").and_then(|x| x.as_f64()) {
            Some(c) => format!("{c:.1}"),
            None => "—".into(),
        }
        .into(),
    );
    ui.set_cpu_unit(if v.get("cpu_pct").and_then(|x| x.as_f64()).is_some() { "%" } else { "" }.into());
    ui.set_mem_text(
        match (
            v.get("mem_used_mb").and_then(|x| x.as_u64()),
            v.get("mem_load").and_then(|x| x.as_u64()),
        ) {
            (Some(u), Some(l)) => {
                ui.set_mem_sub(format!("已用 {:.1} GB / 共 {:.1} GB", u as f64 / 1024.0,
                    v.get("mem_total_mb").and_then(|x| x.as_u64()).unwrap_or(0) as f64 / 1024.0).into());
                format!("{l}")
            }
            _ => {
                ui.set_mem_sub("未读取".into());
                "—".into()
            }
        }
        .into(),
    );
    ui.set_mem_unit(if v.get("mem_load").and_then(|x| x.as_u64()).is_some() { "%" } else { "" }.into());
    ui.set_disp_text(
        match (
            v.get("display").and_then(|d| d.get("w")).and_then(|x| x.as_u64()),
            v.get("display").and_then(|d| d.get("hz")).and_then(|x| x.as_u64()),
        ) {
            (Some(w), Some(hz)) if w > 0 => {
                let h = v.get("display").and_then(|d| d.get("h")).and_then(|x| x.as_u64()).unwrap_or(0);
                ui.set_disp_sub(format!("{w} × {h} 像素").into());
                format!("{hz}")
            }
            _ => {
                ui.set_disp_sub("未读取".into());
                "—".into()
            }
        }
        .into(),
    );
    ui.set_disp_unit(if v.get("display").and_then(|d| d.get("w")).and_then(|x| x.as_u64()).unwrap_or(0) > 0 { "Hz" } else { "" }.into());
    ui.set_ver_text(
        match v.get("wmi_ver").and_then(|x| x.as_u64()) {
            Some(w) => format!("0x{w:08x}"),
            None => "未知".into(),
        }
        .into(),
    );

    let b = |k: &str| v.get(k).and_then(|x| x.as_u64()).map(|n| n != 0);
    if let Some(x) = b("win_lock") {
        ui.set_win_lock(x);
    }
    if let Some(x) = b("fn_lock") {
        ui.set_fn_lock(x);
    }
    if let Some(x) = b("copilot_lock") {
        ui.set_copilot_lock(x);
    }
    if let Some(x) = b("turbo") {
        ui.set_turbo(x);
    }
    ui.set_locks_ready(b("win_lock").is_some());

    if ok {
        ui.set_status_err(false);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() + 8 * 3600)
            .unwrap_or(0);
        let hh = (now / 3600) % 24;
        let mm = (now / 60) % 60;
        let ss = now % 60;
        ui.set_status_text(format!("已连接 · 守护进程 127.0.0.1:47321 · {hh:02}:{mm:02}:{ss:02}").into());
    }
}

/// Direct Win32 registry helpers (NEVER spawn `reg.exe` — a console subprocess
/// spawned from a GUI app pops/flashes a black console window).
#[cfg(windows)]
fn reg_read_dword(subkey: &str, value: &str) -> Option<u32> {
    use windows::core::PCWSTR;
    use windows::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ, REG_DWORD,
    };
    let k: Vec<u16> = subkey.encode_utf16().chain(std::iter::once(0)).collect();
    let v: Vec<u16> = value.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER, PCWSTR(k.as_ptr()), None, KEY_READ, &mut hkey).is_err() {
            return None;
        }
        let mut ty = REG_DWORD;
        let mut data: u32 = 0;
        let mut cb = std::mem::size_of::<u32>() as u32;
        let res = RegQueryValueExW(
            hkey,
            PCWSTR(v.as_ptr()),
            None,
            Some(&mut ty),
            Some(&mut data as *mut u32 as *mut u8),
            Some(&mut cb),
        );
        let _ = RegCloseKey(hkey);
        if res.is_ok() && ty == REG_DWORD { Some(data) } else { None }
    }
}

#[cfg(not(windows))]
fn reg_read_dword(_subkey: &str, _value: &str) -> Option<u32> { None }

#[cfg(windows)]
fn reg_write_dword(subkey: &str, value: &str, data: u32) {
    use windows::core::PCWSTR;
    use windows::Win32::System::Registry::{
        RegCloseKey, RegCreateKeyExW, RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_WRITE, REG_DWORD,
        REG_OPTION_NON_VOLATILE,
    };
    let k: Vec<u16> = subkey.encode_utf16().chain(std::iter::once(0)).collect();
    let v: Vec<u16> = value.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let mut hkey = HKEY::default();
        if RegCreateKeyExW(
            HKEY_CURRENT_USER, PCWSTR(k.as_ptr()), None, None,
            REG_OPTION_NON_VOLATILE, KEY_WRITE, None, &mut hkey, None,
        ).is_err() {
            return;
        }
        let _ = RegSetValueExW(hkey, PCWSTR(v.as_ptr()), None, REG_DWORD, Some(&data.to_le_bytes()));
        let _ = RegCloseKey(hkey);
    }
}

#[cfg(not(windows))]
fn reg_write_dword(_subkey: &str, _value: &str, _data: u32) {}

fn system_dark_mode() -> bool {
    // AppsUseLightTheme == 0 means dark mode.
    reg_read_dword(
        r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize",
        "AppsUseLightTheme",
    ) == Some(0)
}

/// Theme modes: 0 = follow system, 1 = light, 2 = dark.
fn resolve_dark(mode: i32) -> bool {
    match mode {
        1 => false,
        2 => true,
        _ => system_dark_mode(),
    }
}

#[cfg(windows)]
fn read_saved_theme_mode() -> i32 {
    match reg_read_dword(r"Software\MechrevoNext", "ThemeMode") {
        Some(1) => 1,
        Some(2) => 2,
        _ => 0,
    }
}

#[cfg(not(windows))]
fn read_saved_theme_mode() -> i32 { 0 }

#[cfg(windows)]
fn save_theme_mode(mode: i32) {
    reg_write_dword(r"Software\MechrevoNext", "ThemeMode", mode as u32);
}

#[cfg(not(windows))]
fn save_theme_mode(_mode: i32) {}

fn hex(s: &str) -> slint::Color {
    let v = u32::from_str_radix(s.trim_start_matches('#'), 16).unwrap_or(0);
    slint::Color::from_rgb_u8(((v >> 16) & 0xFF) as u8, ((v >> 8) & 0xFF) as u8, (v & 0xFF) as u8)
}

fn apply_theme(ui: &App, dark: bool) {
    let t = ui.global::<Tokens>();
    if dark {
        t.set_bg(hex("#161619"));
        t.set_card(hex("#202024"));
        t.set_card2(hex("#28282d"));
        t.set_line(hex("#303037"));
        t.set_line2(hex("#2a2a31"));
        t.set_fg(hex("#f2f2f7"));
        t.set_fg2(hex("#c7c7d0"));
        t.set_muted(hex("#a0a0ac"));
        t.set_faint(hex("#787885"));
        t.set_accent(hex("#7c6cff"));
        t.set_accent_soft(hex("#2d2a4a"));
        t.set_accent_fg(hex("#ffffff"));
        t.set_pill(hex("#2d2d34"));
        t.set_pill_hover(hex("#36363f"));
        t.set_seg_track(hex("#2a2a31"));
        t.set_seg_thumb(hex("#4a4a56"));
        t.set_seg_edge(hex("#5a5a68"));
        t.set_green(hex("#5fd38d"));
        t.set_green_bg(hex("#1d3527"));
        t.set_red(hex("#ff8a80"));
        t.set_red_bg(hex("#3d2426"));
        t.set_knob(hex("#ffffff"));
    } else {
        t.set_bg(hex("#f5f5f7"));
        t.set_card(hex("#ffffff"));
        t.set_card2(hex("#f8f8fb"));
        t.set_line(hex("#e5e5ea"));
        t.set_line2(hex("#efeff4"));
        t.set_fg(hex("#1d1d1f"));
        t.set_fg2(hex("#424248"));
        t.set_muted(hex("#6e6e78"));
        t.set_faint(hex("#9898a4"));
        t.set_accent(hex("#5b4bf0"));
        t.set_accent_soft(hex("#eeedfd"));
        t.set_accent_fg(hex("#ffffff"));
        t.set_pill(hex("#f0f0f4"));
        t.set_pill_hover(hex("#e8e8ef"));
        t.set_seg_track(hex("#ececf1"));
        t.set_seg_thumb(hex("#ffffff"));
        t.set_seg_edge(hex("#dcdce4"));
        t.set_green(hex("#15803d"));
        t.set_green_bg(hex("#e4f5ea"));
        t.set_red(hex("#c62828"));
        t.set_red_bg(hex("#fdeaea"));
        t.set_knob(hex("#ffffff"));
    }
}

fn main() -> Result<(), slint::PlatformError> {
    let args: Vec<String> = std::env::args().collect();
    let minimized = args.iter().any(|a| a == "--minimized");

    #[cfg(windows)]
    let _instance_guard = match winfocus::acquire_single_instance() {
        Some(g) => g,
        None => {
            if !minimized {
                winfocus::focus_existing_instance();
            }
            return Ok(());
        }
    };

    let ui = App::new()?;
    // Startup priority: --dark/--light flags (session-only override, not persisted)
    // > saved ThemeMode registry preference > follow system (0).
    let cli_override = if args.iter().any(|a| a == "--dark") {
        Some(2)
    } else if args.iter().any(|a| a == "--light") {
        Some(1)
    } else {
        None
    };
    let initial_mode = cli_override.unwrap_or_else(read_saved_theme_mode);
    let cli_override = cli_override.is_some();
    ui.set_theme_mode(initial_mode);
    apply_theme(&ui, resolve_dark(initial_mode));

    let cli_override = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(cli_override));
    // Persist theme preference and re-apply immediately (shared by header
    // segmented control and tray menu items).
    let apply_user_theme = {
        let weak = ui.as_weak();
        let cli_flag = cli_override.clone();
        move |mode: i32| {
            cli_flag.store(false, std::sync::atomic::Ordering::Relaxed);
            if let Some(ui) = weak.upgrade() {
                ui.set_theme_mode(mode);
                apply_theme(&ui, resolve_dark(mode));
            }
            save_theme_mode(mode);
        }
    };
    ui.on_set_theme(apply_user_theme.clone());

    let window_active = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(!minimized));

    // Closing the window hides it (the app keeps living in the tray); only
    // "退出" in the tray menu actually quits.
    let active_on_close = window_active.clone();
    ui.window().on_close_requested(move || {
        active_on_close.store(false, std::sync::atomic::Ordering::Relaxed);
        slint::CloseRequestResponse::HideWindow
    });

    let tray = Tray::new()?;
    {
        let weak = ui.as_weak();
        let active_on_tray = window_active.clone();
        tray.on_open_window(move || {
            if let Some(ui) = weak.upgrade() {
                let _ = ui.show();
                active_on_tray.store(true, std::sync::atomic::Ordering::Relaxed);
                #[cfg(windows)]
                winfocus::focus_own_window();
            }
        });
    }
    tray.on_quit_app(|| {
        let _ = slint::quit_event_loop();
    });
    tray.on_set_theme(apply_user_theme);
    tray.show()?;

    // Follow-system live watcher: only active in mode 0 (and not pinned by CLI flag).
    {
        let weak = ui.as_weak();
        let cli_flag = cli_override.clone();
        std::thread::spawn(move || {
            let mut last_sys = system_dark_mode();
            loop {
                std::thread::sleep(Duration::from_millis(1200));
                let cur_sys = system_dark_mode();
                if cur_sys != last_sys {
                    last_sys = cur_sys;
                    if !cli_flag.load(std::sync::atomic::Ordering::Relaxed) {
                        let weak2 = weak.clone();
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(ui) = weak2.upgrade() {
                                if ui.get_theme_mode() == 0 {
                                    apply_theme(&ui, cur_sys);
                                }
                            }
                        });
                    }
                }
            }
        });
    }

    let (tx, rx) = mpsc::channel::<Value>();
    {
        let weak = ui.as_weak();
        let active_bg = window_active.clone();
        std::thread::spawn(move || {
            let mut next_poll = Instant::now();
            loop {
                let mut wrote_something = false;
                let mut want_refresh = false;
                while let Ok(cmd) = rx.try_recv() {
                    if cmd.get("cmd").and_then(|c| c.as_str()) == Some("set") {
                        wrote_something = true;
                        let resp = rpc(cmd);
                        let weak2 = weak.clone();
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(ui) = weak2.upgrade() {
                                apply_state(&ui, &resp);
                            }
                        });
                        next_poll = Instant::now() + Duration::from_millis(800);
                    } else {
                        want_refresh = true;
                    }
                }
                let interval = if active_bg.load(std::sync::atomic::Ordering::Relaxed) {
                    Duration::from_millis(1100)
                } else {
                    Duration::from_millis(5000)
                };
                if !wrote_something && (want_refresh || Instant::now() >= next_poll) {
                    let resp = rpc(json!({"cmd": "state"}));
                    next_poll = Instant::now() + interval;
                    let weak2 = weak.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = weak2.upgrade() {
                            apply_state(&ui, &resp);
                        }
                    });
                }
                std::thread::sleep(Duration::from_millis(30));
            }
        });
    }

    let tx_refresh = tx.clone();
    ui.on_refresh(move || {
        let _ = tx_refresh.send(json!({"cmd": "state"}));
    });
    let tx_mode = tx.clone();
    ui.on_set_mode(move |m| {
        let _ = tx_mode.send(json!({"cmd": "set", "target": "perf_mode", "value": m}));
    });
    let tx_toggle = tx.clone();
    ui.on_toggle(move |target, v| {
        let _ = tx_toggle.send(json!({"cmd": "set", "target": target.as_str(), "value": v}));
    });

    if !minimized {
        ui.show()?;
    }
    // run_event_loop (not run_event_loop_until_quit) is enough: the visible
    // tray icon keeps the loop alive while the window is hidden.
    slint::run_event_loop()
}

#[cfg(test)]
mod tests {
    use super::thousands;

    #[test]
    fn thousands_formats() {
        assert_eq!(thousands(0), "0");
        assert_eq!(thousands(4219), "4,219");
        assert_eq!(thousands(1234567), "1,234,567");
    }

    #[test]
    fn fan_text_handles_null_slot_without_shifting() {
        let v = serde_json::json!({"fans": [null, 4000]});
        let fans = v.get("fans").and_then(|x| x.as_array());
        let fan_text = |i: usize| -> String {
            fans.and_then(|a| a.get(i))
                .and_then(|x| x.as_u64())
                .map(|r| format!("{} RPM", thousands(r)))
                .unwrap_or_else(|| "未知".into())
        };
        assert_eq!(fan_text(0), "未知");
        assert_eq!(fan_text(1), "4,000 RPM");
        assert_eq!(fan_text(2), "未知");
    }
}
