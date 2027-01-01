#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::cell::RefCell;
use std::collections::HashSet;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::rc::Rc;
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use slint::ComponentHandle;
use slint::Model as _;

slint::include_modules!();

#[cfg(windows)]
mod winfocus;

const DAEMON: &str = "127.0.0.1:47321";

thread_local! {
    static LAST_PWM: std::cell::Cell<i32> = const { std::cell::Cell::new(-1) };
}

fn scene_perf_index(m: Option<u64>) -> i32 {
    match m {
        Some(1) => 1,
        Some(2) => 2,
        _ => 0,
    }
}

fn scene_fan_index(s: &str) -> i32 {
    match s {
        "auto" => 1,
        "quiet" => 2,
        "balanced" => 3,
        "performance" => 4,
        _ => 0,
    }
}

fn scene_perf_json(idx: i32) -> Value {
    match idx {
        1 => json!(1),
        2 => json!(2),
        _ => Value::Null,
    }
}

fn scene_fan_json(idx: i32) -> Value {
    match idx {
        1 => json!("auto"),
        2 => json!("quiet"),
        3 => json!("balanced"),
        4 => json!("performance"),
        _ => Value::Null,
    }
}

fn action_label(perf: Option<u64>, fan: Option<&str>) -> String {
    let mut parts = Vec::new();
    match perf {
        Some(1) => parts.push("标准"),
        Some(2) => parts.push("高性能"),
        _ => {}
    }
    match fan {
        Some("auto") => parts.push("风扇 自动"),
        Some("quiet") => parts.push("风扇 静音"),
        Some("balanced") => parts.push("风扇 均衡"),
        Some("performance") => parts.push("风扇 高性能"),
        _ => {}
    }
    if parts.is_empty() {
        "不干预".into()
    } else {
        parts.join(" + ")
    }
}

fn days_label(mask: u64) -> &'static str {
    match mask {
        0x1F => "工作日",
        0x60 => "周末",
        0x7F => "每天",
        _ => "自定义",
    }
}

fn schedule_items(sc: &Value) -> Vec<slint::SharedString> {
    let action = |rule: &Value| {
        action_label(
            rule.pointer("/action/perf_mode").and_then(|x| x.as_u64()),
            rule.pointer("/action/fan_mode").and_then(|x| x.as_str()),
        )
    };
    sc.get("schedules")
        .and_then(|x| x.as_array())
        .map(|arr| {
            arr.iter()
                .map(|r| {
                    let start = r.get("start").and_then(|x| x.as_str()).unwrap_or("--:--");
                    let end = r.get("end").and_then(|x| x.as_str()).unwrap_or("--:--");
                    let days = days_label(r.get("days").and_then(|x| x.as_u64()).unwrap_or(0));
                    format!("{start}–{end} · {days} · {}", action(r)).into()
                })
                .collect()
        })
        .unwrap_or_default()
}

fn process_items(sc: &Value) -> Vec<slint::SharedString> {
    let action = |rule: &Value| {
        action_label(
            rule.pointer("/action/perf_mode").and_then(|x| x.as_u64()),
            rule.pointer("/action/fan_mode").and_then(|x| x.as_str()),
        )
    };
    sc.get("processes")
        .and_then(|x| x.as_array())
        .map(|arr| {
            arr.iter()
                .map(|r| {
                    let name = r.get("process").and_then(|x| x.as_str()).unwrap_or("?");
                    format!("{name} → {}", action(r)).into()
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Latest automation configuration, cached so rule add/delete can send a full
/// `scene_set` without clobbering fields owned by other UI controls.
#[derive(Default)]
struct SceneRules {
    enabled: bool,
    ac_perf: i32,
    ac_fan: i32,
    bat_perf: i32,
    bat_fan: i32,
    schedules: Vec<Value>,
    processes: Vec<Value>,
}

fn update_scene_rules(cache: &Arc<Mutex<SceneRules>>, v: &Value) {
    let Some(sc) = v.get("scene").filter(|x| !x.is_null()) else {
        return;
    };
    let Ok(mut c) = cache.lock() else { return };
    c.enabled = sc.get("enabled").and_then(|x| x.as_bool()).unwrap_or(false);
    let ac = sc.get("ac");
    let bat = sc.get("battery");
    c.ac_perf = scene_perf_index(ac.and_then(|a| a.get("perf_mode")).and_then(|x| x.as_u64()));
    c.ac_fan = ac
        .and_then(|a| a.get("fan_mode"))
        .and_then(|x| x.as_str())
        .map(scene_fan_index)
        .unwrap_or(0);
    c.bat_perf = scene_perf_index(bat.and_then(|a| a.get("perf_mode")).and_then(|x| x.as_u64()));
    c.bat_fan = bat
        .and_then(|a| a.get("fan_mode"))
        .and_then(|x| x.as_str())
        .map(scene_fan_index)
        .unwrap_or(0);
    c.schedules = sc
        .get("schedules")
        .and_then(|x| x.as_array())
        .cloned()
        .unwrap_or_default();
    c.processes = sc
        .get("processes")
        .and_then(|x| x.as_array())
        .cloned()
        .unwrap_or_default();
}

fn scene_set_with_rules(c: &SceneRules) -> Value {
    json!({
        "cmd": "scene_set",
        "enabled": c.enabled,
        "ac": {"perf_mode": scene_perf_json(c.ac_perf), "fan_mode": scene_fan_json(c.ac_fan)},
        "battery": {"perf_mode": scene_perf_json(c.bat_perf), "fan_mode": scene_fan_json(c.bat_fan)},
        "schedules": c.schedules,
        "processes": c.processes,
    })
}

#[derive(Default)]
struct ToastState {
    initialized: bool,
    seen: HashSet<String>,
}

fn alert_event_key(ev: &Value) -> Option<String> {
    let t = ev.get("t")?.as_u64()?;
    let id = ev.get("id")?.as_str()?;
    Some(format!("{t}:{id}"))
}

/// Newly raised alerts since the previous state snapshot. The first snapshot
/// only seeds the seen-set so restarting the tray app never replays old alerts.
fn collect_new_alerts(v: &Value, st: &mut ToastState) -> Vec<(String, String)> {
    let Some(events) = v.get("recent_alert_events").and_then(|x| x.as_array()) else {
        return Vec::new();
    };
    if !st.initialized {
        for ev in events {
            if let Some(k) = alert_event_key(ev) {
                st.seen.insert(k);
            }
        }
        st.initialized = true;
        return Vec::new();
    }
    let mut out = Vec::new();
    for ev in events {
        let Some(key) = alert_event_key(ev) else {
            continue;
        };
        if st.seen.insert(key) {
            let text = ev.get("text").and_then(|x| x.as_str()).unwrap_or("");
            if !text.is_empty() {
                let level = ev
                    .get("level")
                    .and_then(|x| x.as_str())
                    .unwrap_or("warn")
                    .to_string();
                out.push((level, text.to_string()));
            }
        }
    }
    if st.seen.len() > 64 {
        st.seen = events.iter().filter_map(alert_event_key).collect();
    }
    out
}

fn maybe_toast(v: &Value, st: &mut ToastState) {
    for (level, text) in collect_new_alerts(v, st) {
        show_toast(&level, &text);
    }
}

fn base64_encode(data: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity((data.len() + 2) / 3 * 4);
    for chunk in data.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((n >> 6) & 63) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(n & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// Windows toast via the WinRT notification API. mmd runs as SYSTEM in session
/// 0, which cannot show toasts to the logged-in user, so the tray app (user
/// session, Medium IL) owns notifications.
#[cfg(windows)]
fn show_toast(level: &str, text: &str) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let title = if level == "crit" {
        "Mechrevo Next · 严重告警"
    } else {
        "Mechrevo Next · 告警"
    };
    let xml = format!(
        "<toast><visual><binding template=\"ToastGeneric\"><text>{}</text><text>{}</text></binding></visual></toast>",
        xml_escape(title),
        xml_escape(text)
    );
    let script = format!(
        "$ErrorActionPreference = 'Stop'\r\n\
[Windows.UI.Notifications.ToastNotificationManager, Windows.UI.Notifications, ContentType = WindowsRuntime] | Out-Null\r\n\
[Windows.Data.Xml.Dom.XmlDocument, Windows.Data.Xml.Dom.XmlDocument, ContentType = WindowsRuntime] | Out-Null\r\n\
$doc = New-Object Windows.Data.Xml.Dom.XmlDocument\r\n\
$doc.LoadXml(@'\r\n{xml}\r\n'@)\r\n\
$toast = [Windows.UI.Notifications.ToastNotification]::new($doc)\r\n\
[Windows.UI.Notifications.ToastNotificationManager]::CreateToastNotifier('MechrevoNext').Show($toast)\r\n"
    );
    let wide: Vec<u8> = script.encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
    let encoded = base64_encode(&wide);
    let _ = std::process::Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-WindowStyle",
            "Hidden",
            "-EncodedCommand",
            &encoded,
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
}

#[cfg(not(windows))]
fn show_toast(_level: &str, _text: &str) {}

fn daemon_addr() -> String {
    std::env::var("MMUI_DAEMON")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DAEMON.to_string())
}

fn rpc(req: Value) -> Value {
    struct Client {
        sock: Option<(TcpStream, BufReader<TcpStream>)>,
    }
    impl Client {
        fn connect(&mut self) -> std::io::Result<()> {
            let s = TcpStream::connect(daemon_addr())?;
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
    ui.set_busy(false);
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
    ui.set_battery_pct_ratio(if v.get("battery_pct").is_some() {
        pct as f32 / 100.0
    } else {
        -1.0
    });
    ui.set_battery_pct_sub(if ac { "已接通电源" } else { "正在使用电池" }.into());

    if let Some(pw) = v.get("battery_power_w").and_then(|x| x.as_f64()) {
        ui.set_batt_power_text(if pw.abs() < 0.05 {
            "0.0".to_string()
        } else if pw > 0.0 {
            format!("+{pw:.1}")
        } else {
            format!("{pw:.1}")
        }
        .into());
        ui.set_batt_power_unit("W".into());
        let volt = v.get("battery_voltage_v").and_then(|x| x.as_f64()).unwrap_or(0.0);
        let state_label = v
            .get("battery_power_state")
            .and_then(|x| x.as_str())
            .unwrap_or("");
        let volt_part = if volt > 1.0 { format!("{volt:.2} V · ") } else { String::new() };
        ui.set_batt_power_sub(format!("{volt_part}{state_label}").into());
    }
    ui.set_battery_pct_text(format!("{pct}").into());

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
    let fan_num = |i: usize| -> String {
        fans.and_then(|a| a.get(i))
            .and_then(|x| x.as_u64())
            .map(thousands)
            .unwrap_or_else(|| "—".into())
    };
    ui.set_fan1_num(fan_num(0).into());
    ui.set_fan2_num(fan_num(1).into());

    let thermal = v.get("thermal_c").and_then(|x| x.as_f64());
    ui.set_temp_text(
        match thermal {
            Some(t) => format!("{t:.1}"),
            None => "—".into(),
        }
        .into(),
    );
    ui.set_temp_unit(if thermal.is_some() { "°C" } else { "" }.into());
    ui.set_temp_hint(
        match thermal {
            Some(t) if t >= 85.0 => "高温",
            Some(t) if t >= 75.0 => "偏高",
            Some(_) => "正常",
            None => "",
        }
        .into(),
    );
    ui.set_cpu_text(
        match v.get("cpu_pct").and_then(|x| x.as_f64()) {
            Some(c) => format!("{c:.1}"),
            None => "—".into(),
        }
        .into(),
    );
    ui.set_cpu_unit(if v.get("cpu_pct").and_then(|x| x.as_f64()).is_some() { "%" } else { "" }.into());
    ui.set_cpu_ratio(
        v.get("cpu_pct")
            .and_then(|x| x.as_f64())
            .map(|c| (c / 100.0).clamp(0.0, 1.0) as f32)
            .unwrap_or(-1.0),
    );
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
    ui.set_mem_ratio(
        v.get("mem_load")
            .and_then(|x| x.as_u64())
            .map(|l| (l as f32 / 100.0).clamp(0.0, 1.0))
            .unwrap_or(-1.0),
    );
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

    if let Some(pm2_ok) = v.get("pm2_ok").and_then(|x| x.as_bool()) {
        ui.set_pm2_ok(pm2_ok);
    }
    if let Some(mode) = v.get("fan_mode").and_then(|x| x.as_str()) {
        ui.set_fan_mode(mode.into());
        let pwm = v.get("fan_pwm").and_then(|x| x.as_u64()).map(|n| n as i32).unwrap_or(-1);
        ui.set_fan_pwm(pwm);
        if (10..=100).contains(&pwm) {
            let changed = LAST_PWM.with(|c| c.replace(pwm) != pwm);
            if changed {
                ui.set_pwm_draft(pwm);
                ui.set_pwm_input(pwm.to_string().into());
            }
        }
        let hint = match mode {
            "auto" => "固件自动调速（按温度曲线控制）".to_string(),
            "quiet" => "静音软件曲线 · 低温低噪，高温平滑升速".to_string(),
            "balanced" => "均衡软件曲线 · 每 2 秒按温度调占空比".to_string(),
            "performance" => "高性能软件曲线 · 优先压低核心温度".to_string(),
            "manual" if pwm >= 0 => format!("手动固定占空比 {pwm}% · 切回自动或停止服务恢复固件"),
            _ => "自定义温度-PWM 曲线".to_string(),
        };
        ui.set_fan_hint(hint.into());
    }
    if let Some(bl) = v.get("battery_limit") {
        if !bl.is_null() {
            let en = bl.get("enabled").and_then(|x| x.as_bool()).unwrap_or(false);
            let lo = bl.get("lower").and_then(|x| x.as_u64()).unwrap_or(0) as i32;
            let hi = bl.get("upper").and_then(|x| x.as_u64()).unwrap_or(0) as i32;
            ui.set_battery_limit_enabled(en);
            ui.set_battery_limit_lower(lo);
            ui.set_battery_limit_upper(hi);
            ui.set_battery_limit_hint(
                if en {
                    format!("充电至约 {lo}% 停止 · 滞回上限 {hi}%")
                } else if lo > 0 {
                    format!("未开启限充 · 当前正常充至 100%")
                } else {
                    "未开启限充 · 默认充至 100%".to_string()
                }
                .into(),
            );
            ui.set_battery_limit_short(if en { format!("限充 {lo}%") } else { String::new() }.into());
        }
    }
    let kb_ready = v.get("kb_backlight_ok").and_then(|x| x.as_bool()).unwrap_or(false);
    ui.set_kb_light_ready(kb_ready);
    if let Some(lvl) = v.get("kb_backlight").and_then(|x| x.as_u64()) {
        ui.set_kb_backlight(lvl as i32);
    }

    // Battery health & charge statistics
    let health = v.get("battery_health").filter(|h| !h.is_null());
    let mwh_to_wh = |x: Option<&Value>| -> Option<f64> {
        x.and_then(|n| n.as_f64()).map(|m| (m / 100.0).round() / 10.0)
    };
    let health_pct = health
        .and_then(|h| h.get("health_pct"))
        .and_then(|x| x.as_f64());
    let design_wh = mwh_to_wh(health.and_then(|h| h.get("design_mwh")));
    let full_wh = mwh_to_wh(health.and_then(|h| h.get("full_charged_mwh")));
    ui.set_bat_health_text(
        health_pct
            .map(|p| format!("{p:.1}"))
            .unwrap_or_else(|| "—".into())
            .into(),
    );
    ui.set_bat_health_ratio(
        health_pct
            .map(|p| (p / 100.0).clamp(0.0, 1.0) as f32)
            .unwrap_or(-1.0),
    );
    ui.set_bat_design_text(
        design_wh
            .map(|w| format!("{w:.1}"))
            .unwrap_or_else(|| "—".into())
            .into(),
    );
    ui.set_bat_full_text(
        full_wh
            .map(|w| format!("{w:.1}"))
            .unwrap_or_else(|| "—".into())
            .into(),
    );
    ui.set_bat_gap_text(
        match (design_wh, full_wh) {
            (Some(d), Some(f)) => {
                let gap = f - d;
                if gap.abs() < 0.05 {
                    "与设计一致".into()
                } else if gap < 0.0 {
                    format!("较设计 −{:.1} Wh", -gap)
                } else {
                    format!("较设计 +{:.1} Wh", gap)
                }
            }
            _ => "".into(),
        }
        .into(),
    );
    ui.set_bat_cycle_text(
        health
            .and_then(|h| h.get("cycle_count"))
            .and_then(|x| x.as_u64())
            .map(|c| c.to_string())
            .unwrap_or_else(|| "—".into())
            .into(),
    );
    let stats = v.get("battery_stats").filter(|s| !s.is_null());
    let stat_fmt = |key: &str| -> String {
        stats
            .and_then(|s| s.get(key))
            .and_then(|x| x.as_f64())
            .map(|w| {
                if w >= 1000.0 {
                    format!("{w:.0}")
                } else if w >= 100.0 {
                    format!("{w:.1}")
                } else {
                    format!("{w:.2}")
                }
            })
            .unwrap_or_else(|| "—".into())
    };
    ui.set_bat_today_charge_text(stat_fmt("today_charged_wh").into());
    ui.set_bat_today_discharge_text(stat_fmt("today_discharged_wh").into());
    ui.set_bat_total_charge_text(stat_fmt("total_charged_wh").into());
    ui.set_bat_total_discharge_text(stat_fmt("total_discharged_wh").into());

    // Scene automation
    if let Some(sc) = v.get("scene").filter(|x| !x.is_null()) {
        ui.set_scene_enabled(sc.get("enabled").and_then(|x| x.as_bool()).unwrap_or(false));
        let ac = sc.get("ac");
        let bat = sc.get("battery");
        ui.set_scene_ac_perf(
            scene_perf_index(ac.and_then(|a| a.get("perf_mode")).and_then(|x| x.as_u64())),
        );
        ui.set_scene_ac_fan(
            ac.and_then(|a| a.get("fan_mode"))
                .and_then(|x| x.as_str())
                .map(scene_fan_index)
                .unwrap_or(0),
        );
        ui.set_scene_bat_perf(
            scene_perf_index(bat.and_then(|a| a.get("perf_mode")).and_then(|x| x.as_u64())),
        );
        ui.set_scene_bat_fan(
            bat.and_then(|a| a.get("fan_mode"))
                .and_then(|x| x.as_str())
                .map(scene_fan_index)
                .unwrap_or(0),
        );
        ui.set_schedule_items(slint::ModelRc::new(slint::VecModel::from(schedule_items(sc))));
        ui.set_process_items(slint::ModelRc::new(slint::VecModel::from(process_items(sc))));
    }
    if let Some(auto) = v.get("automation").filter(|x| !x.is_null()) {
        let enabled = auto.get("enabled").and_then(|x| x.as_bool()).unwrap_or(false);
        let cur = match auto.get("current_source").and_then(|x| x.as_str()) {
            Some("ac") => "交流电源",
            Some("battery") => "电池供电",
            _ => "未知电源",
        };
        let status = if !enabled {
            format!("未启用 · 当前：{cur}")
        } else {
            let at = auto
                .get("last_applied_at")
                .and_then(|x| x.as_str())
                .unwrap_or("");
            let trigger = auto.get("trigger").and_then(|x| x.as_str()).unwrap_or("");
            let failed = auto.get("last_error").and_then(|x| x.as_str()).is_some();
            if failed {
                format!("已启用 · 当前：{cur} · 上次应用失败（详见 mmd.log）")
            } else if at.is_empty() {
                format!("已启用 · 当前：{cur} · 等待首次稳定")
            } else if trigger.is_empty() {
                format!("已启用 · 当前：{cur} · 上次应用 {at}")
            } else {
                format!("已启用 · 当前：{cur} · {trigger} · 上次应用 {at}")
            }
        };
        ui.set_scene_status(status.into());
    }

    // Active alerts
    let mut alert_texts: Vec<String> = Vec::new();
    if let Some(arr) = v.get("alerts").and_then(|x| x.as_array()) {
        for a in arr {
            if let Some(t) = a.get("text").and_then(|x| x.as_str()) {
                alert_texts.push(t.to_string());
            }
        }
    }
    ui.set_has_alert(!alert_texts.is_empty());
    ui.set_alert_text(alert_texts.join("  ·  ").into());
    ui.set_alert_count(alert_texts.len() as i32);

    if ok {
        ui.set_status_err(false);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() + 8 * 3600)
            .unwrap_or(0);
        let hh = (now / 3600) % 24;
        let mm = (now / 60) % 60;
        let ss = now % 60;
        ui.set_status_text(format!("已连接 · 更新于 {hh:02}:{mm:02}:{ss:02}").into());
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

#[cfg(windows)]
fn reg_write_string(subkey: &str, value: &str, data: &str) {
    use windows::core::PCWSTR;
    use windows::Win32::System::Registry::{
        RegCloseKey, RegCreateKeyExW, RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_WRITE,
        REG_OPTION_NON_VOLATILE, REG_SZ,
    };
    let k: Vec<u16> = subkey.encode_utf16().chain(std::iter::once(0)).collect();
    let v: Vec<u16> = value.encode_utf16().chain(std::iter::once(0)).collect();
    let d: Vec<u16> = data.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let mut hkey = HKEY::default();
        if RegCreateKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(k.as_ptr()),
            None,
            None,
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            None,
            &mut hkey,
            None,
        )
        .is_err()
        {
            return;
        }
        let bytes = std::slice::from_raw_parts(d.as_ptr() as *const u8, d.len() * 2);
        let _ = RegSetValueExW(hkey, PCWSTR(v.as_ptr()), None, REG_SZ, Some(bytes));
        let _ = RegCloseKey(hkey);
    }
}

#[cfg(not(windows))]
fn reg_write_string(_subkey: &str, _value: &str, _data: &str) {}

/// Register the AppUserModelID so unpackaged toast notifications can show a
/// friendly app name on Windows 10/11.
fn register_toast_app_id() {
    let key = r"Software\Classes\AppUserModelId\MechrevoNext";
    reg_write_string(key, "DisplayName", "Mechrevo Next");
    reg_write_dword(key, "ShowInSettings", 1);
}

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

#[cfg(windows)]
fn read_saved_page() -> i32 {
    match reg_read_dword(r"Software\MechrevoNext", "Page") {
        Some(p) if p <= 3 => p as i32,
        _ => 0,
    }
}

#[cfg(not(windows))]
fn read_saved_page() -> i32 { 0 }

#[cfg(windows)]
fn save_page(page: i32) {
    reg_write_dword(r"Software\MechrevoNext", "Page", page as u32);
}

#[cfg(not(windows))]
fn save_page(_page: i32) {}

#[cfg(windows)]
fn read_saved_header_items() -> u32 {
    reg_read_dword(r"Software\MechrevoNext", "HeaderItems")
        .map(|b| b & 0xFF)
        .unwrap_or(7)
}

#[cfg(not(windows))]
fn read_saved_header_items() -> u32 { 7 }

#[cfg(windows)]
fn save_header_items(bits: u32) {
    reg_write_dword(r"Software\MechrevoNext", "HeaderItems", bits & 0xFF);
}

#[cfg(not(windows))]
fn save_header_items(_bits: u32) {}

#[cfg(windows)]
fn read_saved_header_style() -> bool {
    reg_read_dword(r"Software\MechrevoNext", "HeaderStyle")
        .map(|v| v == 1)
        .unwrap_or(false)
}

#[cfg(not(windows))]
fn read_saved_header_style() -> bool { false }

#[cfg(windows)]
fn save_header_style(icons: bool) {
    reg_write_dword(r"Software\MechrevoNext", "HeaderStyle", icons as u32);
}

#[cfg(not(windows))]
fn save_header_style(_icons: bool) {}

#[allow(clippy::too_many_arguments)]
fn pack_header_items(
    fan1: bool,
    fan2: bool,
    temp: bool,
    battery: bool,
    cpu: bool,
    mem: bool,
    power: bool,
    display: bool,
) -> u32 {
    (fan1 as u32)
        | ((fan2 as u32) << 1)
        | ((temp as u32) << 2)
        | ((battery as u32) << 3)
        | ((cpu as u32) << 4)
        | ((mem as u32) << 5)
        | ((power as u32) << 6)
        | ((display as u32) << 7)
}

fn unpack_header_items(bits: u32) -> (bool, bool, bool, bool, bool, bool, bool, bool) {
    let b = |n: u32| bits & (1 << n) != 0;
    (b(0), b(1), b(2), b(3), b(4), b(5), b(6), b(7))
}

fn hex(s: &str) -> slint::Color {
    let v = u32::from_str_radix(s.trim_start_matches('#'), 16).unwrap_or(0);
    slint::Color::from_rgb_u8(((v >> 16) & 0xFF) as u8, ((v >> 8) & 0xFF) as u8, (v & 0xFF) as u8)
}

fn apply_theme(ui: &App, dark: bool) {
    #[cfg(windows)]
    sync_titlebar_dwm(ui, dark);
    let t = ui.global::<Tokens>();
    if dark {
        t.set_bg(hex("#161619"));
        t.set_card(hex("#202024"));
        t.set_card2(hex("#2a2a32"));
        t.set_line(hex("#34343c"));
        t.set_line2(hex("#2e2e36"));
        t.set_fg(hex("#f2f2f7"));
        t.set_fg2(hex("#c7c7d0"));
        t.set_muted(hex("#a6a6b2"));
        t.set_faint(hex("#9a9aa8"));
        t.set_accent(hex("#6b5ce6"));
        t.set_accent_fg(hex("#ffffff"));
        t.set_pill(hex("#2e2e36"));
        t.set_pill_hover(hex("#3a3a44"));
        t.set_seg_track(hex("#2f2f38"));
        t.set_seg_thumb(hex("#4a4a56"));
        t.set_seg_edge(hex("#55555f"));
        t.set_switch_off(hex("#45454f"));
        t.set_green(hex("#5fd38d"));
        t.set_green_bg(hex("#1d3527"));
        t.set_red(hex("#ff8a80"));
        t.set_red_bg(hex("#3d2426"));
        t.set_knob(hex("#ffffff"));
    } else {
        t.set_bg(hex("#f5f5f7"));
        t.set_card(hex("#ffffff"));
        t.set_card2(hex("#f1f1f6"));
        t.set_line(hex("#e3e3e9"));
        t.set_line2(hex("#e8e8ee"));
        t.set_fg(hex("#1d1d1f"));
        t.set_fg2(hex("#424248"));
        t.set_muted(hex("#5f5f69"));
        t.set_faint(hex("#6f6f7a"));
        t.set_accent(hex("#5b4bf0"));
        t.set_accent_fg(hex("#ffffff"));
        t.set_pill(hex("#f0f0f4"));
        t.set_pill_hover(hex("#e4e4ec"));
        t.set_seg_track(hex("#e4e4ec"));
        t.set_seg_thumb(hex("#ffffff"));
        t.set_seg_edge(hex("#d0d0da"));
        t.set_switch_off(hex("#c9c9d5"));
        t.set_green(hex("#117535"));
        t.set_green_bg(hex("#e4f5ea"));
        t.set_red(hex("#c62828"));
        t.set_red_bg(hex("#fdeaea"));
        t.set_knob(hex("#ffffff"));
    }
}

fn rgb_colorref(hex_str: &str) -> u32 {
    let v = u32::from_str_radix(hex_str.trim_start_matches('#'), 16).unwrap_or(0);
    let (r, g, b) = ((v >> 16) & 0xFF, (v >> 8) & 0xFF, v & 0xFF);
    // Windows COLORREF is 0x00BBGGRR.
    (b << 16) | (g << 8) | r
}

/// Paint the native non-client caption/border to match the app background and
/// foreground tokens via DWM. Keeps native frame behavior (Snap, resize, min/max/
/// close, shadows) intact — avoids Slint software-renderer artifacts with `no-frame`.
#[cfg(windows)]
fn sync_titlebar_dwm(ui: &App, dark: bool) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWINDOWATTRIBUTE};
    use windows::Win32::UI::WindowsAndMessaging::{
        SetWindowPos, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER,
    };

    let (bg_hex, fg_hex, dark_flag) = if dark {
        ("#161619", "#f2f2f7", 1u32)
    } else {
        ("#f5f5f7", "#1d1d1f", 0u32)
    };
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let slint_handle = ui.window().window_handle();
    let Ok(wh) = slint_handle.window_handle() else { return };
    let RawWindowHandle::Win32(win32_handle) = wh.as_raw() else { return };
    let hwnd = HWND(win32_handle.hwnd.get() as *mut _);
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWINDOWATTRIBUTE(20), // DWMWA_USE_IMMERSIVE_DARK_MODE
            &dark_flag as *const u32 as *const _,
            4,
        );
        // Win11 caption/text/border color overrides (gracefully fail on Win10).
        let bg = rgb_colorref(bg_hex);
        let fg = rgb_colorref(fg_hex);
        let _ = DwmSetWindowAttribute(hwnd, DWMWINDOWATTRIBUTE(35), &bg as *const u32 as *const _, 4);
        let _ = DwmSetWindowAttribute(hwnd, DWMWINDOWATTRIBUTE(36), &fg as *const u32 as *const _, 4);
        let _ = DwmSetWindowAttribute(hwnd, DWMWINDOWATTRIBUTE(34), &bg as *const u32 as *const _, 4);
        let _ = SetWindowPos(
            hwnd,
            None,
            0,
            0,
            0,
            0,
            SWP_FRAMECHANGED | SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER,
        );
    }
}


fn history_bars(v: &Value) -> (Vec<f32>, Vec<f32>) {
    const BARS: usize = 60;
    const TOTAL_SLOTS: usize = 300;
    let mut temp_bars = vec![0f32; BARS];
    let mut fan_bars = vec![0f32; BARS];
    if let Some(samples) = v.get("samples").and_then(|x| x.as_array()) {
        let bucket_span = TOTAL_SLOTS / BARS;
        let offset = TOTAL_SLOTS.saturating_sub(samples.len());
        for (bi, (t_slot, f_slot)) in temp_bars.iter_mut().zip(fan_bars.iter_mut()).enumerate() {
            let mut t_sum = 0f32;
            let mut t_n = 0usize;
            let mut f_sum = 0f32;
            let mut f_n = 0usize;
            for k in 0..bucket_span {
                let slot_idx = bi * bucket_span + k;
                if slot_idx < offset {
                    continue;
                }
                let Some(s) = samples.get(slot_idx - offset) else {
                    continue;
                };
                if let Some(t) = s.get("temp_c").and_then(|x| x.as_f64()) {
                    t_sum += t as f32;
                    t_n += 1;
                }
                let f1 = s.get("fan1").and_then(|x| x.as_u64()).map(|x| x as f32);
                let f2 = s.get("fan2").and_then(|x| x.as_u64()).map(|x| x as f32);
                let f = match (f1, f2) {
                    (Some(a), Some(b)) => Some((a + b) / 2.0),
                    (Some(a), None) => Some(a),
                    (None, Some(b)) => Some(b),
                    _ => None,
                };
                if let Some(f) = f {
                    f_sum += f;
                    f_n += 1;
                }
            }
            if t_n > 0 {
                let avg = t_sum / t_n as f32;
                *t_slot = (avg / 100.0).clamp(0.0, 1.0);
            }
            if f_n > 0 {
                let avg = f_sum / f_n as f32;
                *f_slot = (avg / 6500.0).clamp(0.0, 1.0);
            }
        }
    }
    (temp_bars, fan_bars)
}

fn apply_history(ui: &App, v: &Value) {
    if v.get("ok").and_then(|x| x.as_bool()) != Some(true) {
        return;
    }
    let (temp_bars, fan_bars) = history_bars(v);

    let mut items: Vec<slint::SharedString> = Vec::new();
    if let Some(events) = v.get("alert_events").and_then(|x| x.as_array()) {
        for ev in events.iter().rev().take(6) {
            let t = ev.get("t").and_then(|x| x.as_u64()).unwrap_or(0) + 8 * 3600;
            let hh = (t / 3600) % 24;
            let mm = (t / 60) % 60;
            let ss = t % 60;
            let kind = match ev.get("kind").and_then(|x| x.as_str()) {
                Some("raise") => "告警",
                Some("clear") => "恢复",
                _ => "事件",
            };
            let text = ev.get("text").and_then(|x| x.as_str()).unwrap_or("");
            items.push(format!("{hh:02}:{mm:02}:{ss:02}  {kind}  {text}").into());
        }
    }
    HISTORY_MODELS.with(|cell| {
        let mut guard = cell.borrow_mut();
        if let Some(models) = guard.as_ref() {
            update_model(&models.temp, &temp_bars);
            update_model(&models.fan, &fan_bars);
            update_model(&models.alerts, &items);
        } else {
            let models = HistoryModels {
                temp: Rc::new(slint::VecModel::from(temp_bars)),
                fan: Rc::new(slint::VecModel::from(fan_bars)),
                alerts: Rc::new(slint::VecModel::from(items)),
            };
            ui.set_temp_bars(slint::ModelRc::new(models.temp.clone()));
            ui.set_fan_bars(slint::ModelRc::new(models.fan.clone()));
            ui.set_alert_items(slint::ModelRc::new(models.alerts.clone()));
            *guard = Some(models);
        }
    });
}

struct HistoryModels {
    temp: Rc<slint::VecModel<f32>>,
    fan: Rc<slint::VecModel<f32>>,
    alerts: Rc<slint::VecModel<slint::SharedString>>,
}

thread_local! {
    static HISTORY_MODELS: RefCell<Option<HistoryModels>> = const { RefCell::new(None) };
}

fn update_model<T: Clone + PartialEq + 'static>(model: &slint::VecModel<T>, next: &[T]) {
    if model.row_count() != next.len() {
        model.set_vec(next.to_vec());
        return;
    }
    for (index, value) in next.iter().enumerate() {
        if model.row_data(index).as_ref() != Some(value) {
            model.set_row_data(index, value.clone());
        }
    }
}

fn apply_tray(tray: &Tray, v: &Value) {
    let has_snapshot = v.get("mem_total_mb").is_some()
        || v.get("perf_mode").is_some()
        || v.get("thermal_c").is_some();
    if !has_snapshot {
        return;
    }
    let mode = match v.get("perf_mode").and_then(|x| x.as_u64()) {
        Some(2) => "高性能",
        Some(1) => "标准",
        _ => "—",
    };
    let temp = v
        .get("thermal_c")
        .and_then(|x| x.as_f64())
        .map(|t| format!("{t:.1}°C"))
        .unwrap_or_else(|| "—".into());
    let alert = v
        .get("alerts")
        .and_then(|x| x.as_array())
        .and_then(|a| a.first())
        .and_then(|a| a.get("text"))
        .and_then(|x| x.as_str());
    let tip = match alert {
        Some(t) => format!("Mechrevo Next · 告警：{t}"),
        None => format!("Mechrevo Next · {mode} · {temp}"),
    };
    tray.set_tray_tip(tip.into());
    if let Some(p) = v.get("perf_mode").and_then(|x| x.as_u64()) {
        tray.set_perf(p as i32);
    }
    if let Some(m) = v.get("fan_mode").and_then(|x| x.as_str()) {
        tray.set_fan_mode(m.into());
    }
    let battery_preset = match v.get("battery_limit").filter(|b| !b.is_null()) {
        Some(b) if b.get("enabled").and_then(|x| x.as_bool()) == Some(true) => {
            match (
                b.get("lower").and_then(|x| x.as_u64()),
                b.get("upper").and_then(|x| x.as_u64()),
            ) {
                (Some(60), Some(75)) => 1,
                (Some(80), Some(95)) => 2,
                (Some(90), Some(95)) => 3,
                _ => 0,
            }
        }
        _ => 0,
    };
    tray.set_battery_preset(battery_preset);
    if let Some(k) = v.get("kb_backlight").and_then(|x| x.as_u64()) {
        tray.set_kb_level(k as i32);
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
    let initial_page = read_saved_page();
    ui.set_page(initial_page);

    let header_items = read_saved_header_items();
    let (h_fan1, h_fan2, h_temp, h_battery, h_cpu, h_mem, h_power, h_display) = unpack_header_items(header_items);
    ui.set_header_show_fan1(h_fan1);
    ui.set_header_show_fan2(h_fan2);
    ui.set_header_show_temp(h_temp);
    ui.set_header_show_battery(h_battery);
    ui.set_header_show_cpu(h_cpu);
    ui.set_header_show_mem(h_mem);
    ui.set_header_show_power(h_power);
    ui.set_header_show_display(h_display);
    ui.on_header_cfg_changed(|fan1, fan2, temp, battery, cpu, mem, power, display| {
        save_header_items(pack_header_items(fan1, fan2, temp, battery, cpu, mem, power, display));
    });
    ui.set_header_icon_style(read_saved_header_style());
    ui.on_header_style_changed(save_header_style);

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
    let current_page = std::sync::Arc::new(std::sync::atomic::AtomicI32::new(initial_page));
    let scene_cache = Arc::new(Mutex::new(SceneRules::default()));
    let page_for_callback = current_page.clone();
    ui.on_page_changed(move |page| {
        page_for_callback.store(page, std::sync::atomic::Ordering::Relaxed);
        save_page(page);
    });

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
        let tx_tray = tx.clone();
        tray.on_set_perf(move |m| {
            let _ = tx_tray.send(json!({"cmd": "set", "target": "perf_mode", "value": m}));
        });
        let tx_tray = tx.clone();
        tray.on_set_fan(move |mode| {
            let _ = tx_tray.send(json!({"cmd": "fan_set", "mode": mode.as_str()}));
        });
        let tx_tray = tx.clone();
        tray.on_set_battery(move |preset| {
            let req = match preset {
                1 => json!({"cmd": "battery_set", "enabled": true, "lower": 60, "upper": 75}),
                2 => json!({"cmd": "battery_set", "enabled": true, "lower": 80, "upper": 95}),
                3 => json!({"cmd": "battery_set", "enabled": true, "lower": 90, "upper": 95}),
                _ => json!({"cmd": "battery_set", "enabled": false, "lower": 0, "upper": 0}),
            };
            let _ = tx_tray.send(req);
        });
        let tx_tray = tx.clone();
        tray.on_set_kb(move |level| {
            let _ = tx_tray.send(json!({"cmd": "kb_light_set", "level": level}));
        });
    }
    {
        let weak = ui.as_weak();
        let tray_weak = tray.as_weak();
        let active_bg = window_active.clone();
        let page_bg = current_page.clone();
        let cache_bg = scene_cache.clone();
        std::thread::spawn(move || {
            let mut next_poll = Instant::now();
            let mut next_history = Instant::now();
            let mut last_page = -1i32;
            let mut toast_state = ToastState::default();
            loop {
                let mut wrote_something = false;
                let mut want_refresh = false;
                while let Ok(cmd) = rx.try_recv() {
                    let is_write = matches!(
                        cmd.get("cmd").and_then(|c| c.as_str()),
                        Some("set" | "fan_set" | "battery_set" | "kb_light_set" | "scene_set")
                    );
                    if is_write {
                        wrote_something = true;
                        let resp = rpc(cmd);
                        update_scene_rules(&cache_bg, &resp);
                        maybe_toast(&resp, &mut toast_state);
                        let weak2 = weak.clone();
                        let tray2 = tray_weak.clone();
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(ui) = weak2.upgrade() {
                                apply_state(&ui, &resp);
                            }
                            if let Some(tray) = tray2.upgrade() {
                                apply_tray(&tray, &resp);
                            }
                        });
                        next_poll = Instant::now() + Duration::from_millis(800);
                    } else {
                        want_refresh = true;
                    }
                }
                let visible = active_bg.load(std::sync::atomic::Ordering::Relaxed);
                let page = page_bg.load(std::sync::atomic::Ordering::Relaxed);
                if page != last_page {
                    last_page = page;
                    if page == 3 {
                        next_history = Instant::now();
                    }
                }
                let interval = if visible {
                    Duration::from_millis(1100)
                } else {
                    Duration::from_millis(5000)
                };
                if !wrote_something && (want_refresh || Instant::now() >= next_poll) {
                    let resp = rpc(json!({"cmd": "state"}));
                    update_scene_rules(&cache_bg, &resp);
                    maybe_toast(&resp, &mut toast_state);
                    next_poll = Instant::now() + interval;
                    let weak2 = weak.clone();
                    let tray2 = tray_weak.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = weak2.upgrade() {
                            apply_state(&ui, &resp);
                        }
                        if let Some(tray) = tray2.upgrade() {
                            apply_tray(&tray, &resp);
                        }
                    });
                }
                if visible && page == 3 && Instant::now() >= next_history {
                    let hv = rpc(json!({"cmd": "history"}));
                    next_history = Instant::now() + Duration::from_secs(2);
                    let weak2 = weak.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = weak2.upgrade() {
                            apply_history(&ui, &hv);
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
    let tx_fan = tx.clone();
    ui.on_set_fan(move |mode, pwm| {
        let req = if mode.as_str() == "manual" {
            json!({"cmd": "fan_set", "mode": "manual", "pwm": pwm})
        } else {
            json!({"cmd": "fan_set", "mode": mode.as_str()})
        };
        let _ = tx_fan.send(req);
    });
    let tx_batt = tx.clone();
    ui.on_set_battery(move |enabled, lower, upper| {
        let _ = tx_batt.send(json!({
            "cmd": "battery_set", "enabled": enabled, "lower": lower, "upper": upper
        }));
    });
    let tx_scene = tx.clone();
    let cache_scene = scene_cache.clone();
    ui.on_scene_set(move |enabled, ac_perf, ac_fan, bat_perf, bat_fan| {
        if let Ok(mut c) = cache_scene.lock() {
            c.enabled = enabled;
            c.ac_perf = ac_perf;
            c.ac_fan = ac_fan;
            c.bat_perf = bat_perf;
            c.bat_fan = bat_fan;
        }
        let _ = tx_scene.send(json!({
            "cmd": "scene_set",
            "enabled": enabled,
            "ac": {"perf_mode": scene_perf_json(ac_perf), "fan_mode": scene_fan_json(ac_fan)},
            "battery": {"perf_mode": scene_perf_json(bat_perf), "fan_mode": scene_fan_json(bat_fan)},
        }));
    });
    let tx_rule_add = tx.clone();
    let cache_add = scene_cache.clone();
    ui.on_scene_rule_add(move |kind, days, start, end, perf, fan, process| {
        let Ok(mut c) = cache_add.lock() else { return };
        let action = json!({
            "perf_mode": scene_perf_json(perf),
            "fan_mode": scene_fan_json(fan),
        });
        if kind == 0 {
            let mask: u64 = match days {
                1 => 0x1F,
                2 => 0x60,
                _ => 0x7F,
            };
            c.schedules.push(json!({
                "enabled": true,
                "days": mask,
                "start": start.as_str().trim(),
                "end": end.as_str().trim(),
                "action": action,
            }));
        } else {
            let name = process.as_str().trim();
            if name.is_empty() {
                return;
            }
            c.processes.push(json!({
                "enabled": true,
                "process": name,
                "action": action,
            }));
        }
        let req = scene_set_with_rules(&c);
        drop(c);
        let _ = tx_rule_add.send(req);
    });
    let tx_rule_del = tx.clone();
    let cache_del = scene_cache.clone();
    ui.on_scene_rule_del(move |kind, index| {
        let Ok(mut c) = cache_del.lock() else { return };
        let list = if kind == 0 {
            &mut c.schedules
        } else {
            &mut c.processes
        };
        if index < 0 || index as usize >= list.len() {
            return;
        }
        list.remove(index as usize);
        let req = scene_set_with_rules(&c);
        drop(c);
        let _ = tx_rule_del.send(req);
    });
    let tx_kb = tx;
    ui.on_set_kb_light(move |level| {
        let _ = tx_kb.send(json!({"cmd": "kb_light_set", "level": level}));
    });

    if !minimized {
        ui.show()?;
        #[cfg(windows)]
        sync_titlebar_dwm(&ui, resolve_dark(initial_mode));
    }
    register_toast_app_id();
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
    fn header_items_roundtrip() {
        use super::{pack_header_items, unpack_header_items};
        for bits in 0u32..256 {
            let (fan1, fan2, temp, battery, cpu, mem, power, display) = unpack_header_items(bits);
            assert_eq!(pack_header_items(fan1, fan2, temp, battery, cpu, mem, power, display), bits);
        }
        assert_eq!(pack_header_items(true, true, true, false, false, false, false, false), 7);
        assert_eq!(unpack_header_items(0xFF), (true, true, true, true, true, true, true, true));
    }

    #[test]
    fn scene_index_and_json_roundtrip() {
        use super::{scene_fan_index, scene_fan_json, scene_perf_index, scene_perf_json};
        use serde_json::Value;
        assert_eq!(scene_perf_index(Some(1)), 1);
        assert_eq!(scene_perf_index(Some(2)), 2);
        assert_eq!(scene_perf_index(None), 0);
        assert_eq!(scene_perf_json(0), Value::Null);
        assert_eq!(scene_perf_json(1), serde_json::json!(1));
        assert_eq!(scene_perf_json(2), serde_json::json!(2));
        assert_eq!(scene_fan_index("auto"), 1);
        assert_eq!(scene_fan_index("quiet"), 2);
        assert_eq!(scene_fan_index("balanced"), 3);
        assert_eq!(scene_fan_index("performance"), 4);
        assert_eq!(scene_fan_index("bogus"), 0);
        assert_eq!(scene_fan_json(0), Value::Null);
        assert_eq!(scene_fan_json(4), serde_json::json!("performance"));
    }

    #[test]
    fn rule_list_formatting() {
        use super::{action_label, days_label, process_items, schedule_items};
        assert_eq!(action_label(Some(2), Some("performance")), "高性能 + 风扇 高性能");
        assert_eq!(action_label(None, None), "不干预");
        assert_eq!(days_label(0x1F), "工作日");
        assert_eq!(days_label(0x60), "周末");
        assert_eq!(days_label(0x7F), "每天");
        let sc = serde_json::json!({
            "schedules": [{
                "enabled": true, "days": 0x1F, "start": "09:00", "end": "18:00",
                "action": {"perf_mode": 2, "fan_mode": null}
            }],
            "processes": [{
                "enabled": true, "process": "game.exe",
                "action": {"perf_mode": 2, "fan_mode": "performance"}
            }]
        });
        let sched = schedule_items(&sc);
        assert_eq!(sched[0].as_str(), "09:00–18:00 · 工作日 · 高性能");
        let procs = process_items(&sc);
        assert_eq!(procs[0].as_str(), "game.exe → 高性能 + 风扇 高性能");
    }

    #[test]
    fn toast_events_seed_then_dedupe() {
        use super::{collect_new_alerts, ToastState};
        let mut st = ToastState::default();
        let first = serde_json::json!({
            "recent_alert_events": [
                {"t": 100, "id": "overheat", "level": "crit", "text": "old"}
            ]
        });
        assert!(collect_new_alerts(&first, &mut st).is_empty());
        let second = serde_json::json!({
            "recent_alert_events": [
                {"t": 100, "id": "overheat", "level": "crit", "text": "old"},
                {"t": 102, "id": "fan_stall_1", "level": "crit", "text": "风扇停转"}
            ]
        });
        let fresh = collect_new_alerts(&second, &mut st);
        assert_eq!(fresh.len(), 1);
        assert_eq!(fresh[0].1, "风扇停转");
        // Same snapshot again → nothing new.
        assert!(collect_new_alerts(&second, &mut st).is_empty());
    }

    #[test]
    fn base64_matches_known_vectors() {
        use super::base64_encode;
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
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

    #[test]
    fn history_bars_bucket_and_normalize() {
        use serde_json::json;
        let samples: Vec<serde_json::Value> = (0..300u64)
            .map(|i| {
                json!({
                    "t": 1000 + i * 2,
                    "temp_c": if i >= 295 { 88.0 } else { 54.0 },
                    "fan1": 3000,
                    "fan2": null,
                    "cpu_pct": 10.0,
                    "power_w": 0.0
                })
            })
            .collect();
        let (temp, fan) = super::history_bars(&json!({"ok": true, "samples": samples}));
        assert_eq!(temp.len(), 60);
        assert_eq!(fan.len(), 60);
        // 54 °C -> 54 / 100
        assert!((temp[0] - 0.54).abs() < 0.01);
        // last bucket averages samples 295..299 = 88 °C
        assert!((temp[59] - 0.88).abs() < 0.01);
        // 3000 RPM / 6500
        assert!((fan[0] - 3000.0 / 6500.0).abs() < 0.01);

        // A single fresh sample fills only the right-most bucket.
        let v = json!({"ok": true, "samples": [
            {"t": 1, "temp_c": 88.0, "fan1": 6500, "fan2": 6500}
        ]});
        let (temp, fan) = super::history_bars(&v);
        assert!((temp[59] - 0.88).abs() < 0.001);
        assert!(temp[..59].iter().all(|&b| b == 0.0));
        assert_eq!(fan[59], 1.0);
        assert!(fan[..59].iter().all(|&b| b == 0.0));
    }

    #[test]
    fn history_model_updates_in_place_and_handles_resize() {
        use slint::Model as _;

        let model = slint::VecModel::from(vec![0.1f32, 0.2, 0.3]);
        super::update_model(&model, &[0.1, 0.25, 0.3]);
        assert_eq!(model.row_count(), 3);
        assert_eq!(model.row_data(1), Some(0.25));

        super::update_model(&model, &[0.4, 0.5]);
        assert_eq!(model.row_count(), 2);
        assert_eq!(model.row_data(0), Some(0.4));
        assert_eq!(model.row_data(1), Some(0.5));
    }
}

