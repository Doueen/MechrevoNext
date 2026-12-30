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
    let attempt = || -> std::io::Result<Value> {
        let mut s = TcpStream::connect(DAEMON)?;
        s.set_read_timeout(Some(Duration::from_secs(4)))?;
        s.set_write_timeout(Some(Duration::from_secs(4)))?;
        s.write_all(format!("{req}\n").as_bytes())?;
        let mut line = String::new();
        BufReader::new(s).read_line(&mut line)?;
        Ok(serde_json::from_str(&line).unwrap_or_else(
            |_| json!({"ok": false, "error": "invalid reply from daemon"}),
        ))
    };
    attempt().unwrap_or_else(|e| json!({"ok": false, "error": format!("daemon unreachable: {e}")}))
}

fn thousands(v: u64) -> String {
    let s = v.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn apply_state(ui: &App, v: &Value) {
    if v.get("ok").and_then(|x| x.as_bool()) != Some(true) {
        ui.set_status_err(true);
        ui.set_status_text(
            format!("守护进程未响应：{}", v.get("error").and_then(|x| x.as_str()).unwrap_or("未知"))
                .into(),
        );
        return;
    }

    let ac = v.get("ac_online").and_then(|x| x.as_bool()).unwrap_or(false);
    let pct = v.get("battery_pct").and_then(|x| x.as_u64()).unwrap_or(0);
    ui.set_ac_online(ac);
    ui.set_ac_text(format!("{pct}% · {}", if ac { "AC" } else { "电池" }).into());

    let wmi_ok = v.get("wmi_ver").map(|x| !x.is_null()).unwrap_or(false);
    ui.set_wmi_ok(wmi_ok);
    ui.set_wmi_text(if wmi_ok { "固件接口在线" } else { "固件接口不可用" }.into());

    if let Some(m) = v.get("perf_mode").and_then(|x| x.as_u64()) {
        ui.set_perf_mode(m as i32);
    }

    let fans = v.get("fans").and_then(|x| x.as_array());
    let fan_text = |i: usize| -> String {
        fans.and_then(|a| a.get(i))
            .and_then(|x| x.as_u64())
            .map(|r| format!("{} RPM", thousands(r)))
            .unwrap_or_else(|| "未知".into())
    };
    ui.set_fan1_text(fan_text(0).into());
    ui.set_fan2_text(fan_text(1).into());

    ui.set_temp_text(
        match v.get("thermal_c").and_then(|x| x.as_f64()) {
            Some(t) => format!("{t:.1} °C"),
            None => "未知".into(),
        }
        .into(),
    );
    ui.set_cpu_text(
        match v.get("cpu_pct").and_then(|x| x.as_f64()) {
            Some(c) => format!("{c:.1} %"),
            None => "未知".into(),
        }
        .into(),
    );
    ui.set_mem_text(
        match (
            v.get("mem_used_mb").and_then(|x| x.as_u64()),
            v.get("mem_total_mb").and_then(|x| x.as_u64()),
            v.get("mem_load").and_then(|x| x.as_u64()),
        ) {
            (Some(u), Some(t), Some(l)) if t > 0 => {
                format!("{:.1} / {:.1} GB · {l}%", u as f64 / 1024.0, t as f64 / 1024.0)
            }
            _ => "未知".into(),
        }
        .into(),
    );
    ui.set_disp_text(
        match (
            v.get("display").and_then(|d| d.get("w")).and_then(|x| x.as_u64()),
            v.get("display").and_then(|d| d.get("h")).and_then(|x| x.as_u64()),
            v.get("display").and_then(|d| d.get("hz")).and_then(|x| x.as_u64()),
        ) {
            (Some(w), Some(h), Some(hz)) if w > 0 => format!("{w}×{h} @ {hz} Hz"),
            _ => "未知".into(),
        }
        .into(),
    );
    ui.set_power_text(format!("{pct}% {}", if ac { "充电器已接" } else { "电池供电" }).into());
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

fn windows_dark_mode(args: &[String]) -> bool {
    if args.iter().any(|a| a == "--dark") {
        return true;
    }
    if args.iter().any(|a| a == "--light") {
        return false;
    }
    let out = std::process::Command::new("reg")
        .args([
            "query",
            r"HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize",
            "/v",
            "AppsUseLightTheme",
        ])
        .output();
    match out {
        Ok(o) => String::from_utf8_lossy(&o.stdout).contains("0x0"),
        Err(_) => false,
    }
}

fn hex(s: &str) -> slint::Color {
    let v = u32::from_str_radix(s.trim_start_matches('#'), 16).unwrap_or(0);
    slint::Color::from_rgb_u8(((v >> 16) & 0xFF) as u8, ((v >> 8) & 0xFF) as u8, (v & 0xFF) as u8)
}

fn apply_theme(ui: &App, dark: bool) {
    let t = ui.global::<Tokens>();
    if dark {
        t.set_bg(hex("#1a1a1e"));
        t.set_card(hex("#232327"));
        t.set_line(hex("#333339"));
        t.set_line2(hex("#2c2c32"));
        t.set_fg(hex("#ededf1"));
        t.set_fg2(hex("#b9b9c1"));
        t.set_muted(hex("#9c9ca6"));
        t.set_faint(hex("#90909a"));
        t.set_accent(hex("#a5b4fc"));
        t.set_accent_fg(hex("#14142a"));
        t.set_pill(hex("#2d2d33"));
        t.set_seg_track(hex("#26262b"));
        t.set_seg_thumb(hex("#3a3a42"));
        t.set_seg_edge(hex("#4a4a54"));
        t.set_green(hex("#6fd99b"));
        t.set_red(hex("#f28b82"));
        t.set_knob(hex("#e6e6ee"));
    }
}

fn main() -> Result<(), slint::PlatformError> {
    let args: Vec<String> = std::env::args().collect();
    let minimized = args.iter().any(|a| a == "--minimized");

    let ui = App::new()?;
    apply_theme(&ui, windows_dark_mode(&args));

    // Closing the window hides it (the app keeps living in the tray); only
    // "退出" in the tray menu actually quits.
    ui.window().on_close_requested(|| slint::CloseRequestResponse::HideWindow);

    let tray = Tray::new()?;
    {
        let weak = ui.as_weak();
        tray.on_open_window(move || {
            if let Some(ui) = weak.upgrade() {
                let _ = ui.show();
                #[cfg(windows)]
                winfocus::focus_main_window();
            }
        });
    }
    tray.on_quit_app(|| {
        let _ = slint::quit_event_loop();
    });
    tray.show()?;

    let (tx, rx) = mpsc::channel::<Value>();
    {
        let weak = ui.as_weak();
        std::thread::spawn(move || {
            let mut next_poll = Instant::now();
            loop {
                let mut fetched: Option<Value> = None;
                while let Ok(cmd) = rx.try_recv() {
                    fetched = Some(rpc(cmd));
                    next_poll = Instant::now() + Duration::from_millis(400);
                }
                if fetched.is_none() && Instant::now() >= next_poll {
                    fetched = Some(rpc(json!({"cmd": "state"})));
                    next_poll = Instant::now() + Duration::from_secs(1);
                }
                if let Some(resp) = fetched {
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
