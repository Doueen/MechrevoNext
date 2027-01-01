//! mmd: background service (SYSTEM) that owns the WMAA/ACPI-WMI session and
//! serves a local HTTP-less JSON-lines endpoint on 127.0.0.1:47321.
//!
//! Usage:
//!   mmd install     install the Windows service (elevated)
//!   mmd uninstall   remove it (elevated)
//!   mmd run         run the service loop in the console (elevated, for testing)
//!   mmd             SCM entry point (used by the service control manager)

mod proto {
    use serde_json::{json, Value};
    use mm_core::automation::{
        validate_scene_config, ProcessRule, SceneAction, SceneConfig, ScheduleRule,
    };
    use mm_core::fan_curve::{validate_fixed_pwm, validate_points, FanCurvePoint, FanControl};
    use mm_core::pm2::validate_battery_limit;

    pub fn parse_fan_control(req: &Value) -> Result<FanControl, String> {
        let mode = req
            .get("mode")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "missing 'mode'".to_string())?;
        match mode {
            "auto" => Ok(FanControl::Auto),
            "manual" | "fixed" => {
                let pwm = req
                    .get("pwm")
                    .and_then(|v| v.as_u64())
                    .ok_or_else(|| "missing or invalid integer 'pwm'".to_string())?;
                let pwm = u8::try_from(pwm).map_err(|_| "pwm out of u8 range".to_string())?;
                validate_fixed_pwm(pwm)?;
                Ok(FanControl::Fixed { pwm })
            }
            "quiet" | "balanced" | "performance" => {
                let pts = mm_core::fan_curve::preset_curve(mode).unwrap();
                Ok(FanControl::Curve { points: pts })
            }
            "curve" | "custom" => {
                let arr = req
                    .get("points")
                    .and_then(|v| v.as_array())
                    .ok_or_else(|| "missing 'points' array".to_string())?;
                let mut pts = Vec::with_capacity(arr.len());
                for item in arr {
                    let temp_c = item
                        .get("temp_c")
                        .and_then(|v| v.as_f64())
                        .ok_or_else(|| "point missing numeric 'temp_c'".to_string())? as f32;
                    let pwm_u64 = item
                        .get("pwm")
                        .and_then(|v| v.as_u64())
                        .ok_or_else(|| "point missing integer 'pwm'".to_string())?;
                    let pwm = u8::try_from(pwm_u64).map_err(|_| "point pwm out of range".to_string())?;
                    pts.push(FanCurvePoint { temp_c, pwm });
                }
                validate_points(&pts)?;
                Ok(FanControl::Curve { points: pts })
            }
            _ => Err(format!("unknown fan mode: {mode}")),
        }
    }

    /// Ok(Some((enabled, lower, upper))) or Ok(None) to disable-and-clear.
    pub fn parse_battery_set(req: &Value) -> Result<Option<(bool, u8, u8)>, String> {
        let enabled = req
            .get("enabled")
            .and_then(|v| v.as_bool())
            .ok_or_else(|| "missing boolean 'enabled'".to_string())?;
        if !enabled {
            return Ok(None);
        }
        let lower = req
            .get("lower")
            .and_then(|v| v.as_u64())
            .ok_or_else(|| "missing integer 'lower' (T1 stop-charge %)".to_string())?;
        let upper = req.get("upper").and_then(|v| v.as_u64()).unwrap_or(100);
        let lower = u8::try_from(lower).map_err(|_| "lower out of u8 range".to_string())?;
        let upper = u8::try_from(upper).map_err(|_| "upper out of u8 range".to_string())?;
        validate_battery_limit(true, lower, upper)?;
        Ok(Some((true, lower, upper)))
    }

    pub fn is_write_cmd(cmd: &str) -> bool {
        matches!(
            cmd,
            "set" | "fan_set" | "battery_set" | "kb_light_set" | "scene_set"
        )
    }

    /// Parse and validate a `scene_set` request.
    /// `perf_mode`/`fan_mode` may be `null` (or omitted) to leave that knob untouched.
    pub fn parse_scene(req: &Value) -> Result<SceneConfig, String> {
        fn parse_action(req: &Value, key: &str) -> Result<SceneAction, String> {
            let obj = req
                .get(key)
                .ok_or_else(|| format!("missing '{key}' object"))?;
            if !obj.is_object() {
                return Err(format!("'{key}' must be an object"));
            }
            let perf_mode = match obj.get("perf_mode") {
                None | Some(Value::Null) => None,
                Some(v) => {
                    let n = v
                        .as_u64()
                        .ok_or_else(|| format!("{key}.perf_mode must be 1, 2 or null"))?;
                    if n != 1 && n != 2 {
                        return Err(format!("{key}.perf_mode must be 1 or 2 (got {n})"));
                    }
                    Some(n as u8)
                }
            };
            let fan_mode = match obj.get("fan_mode") {
                None | Some(Value::Null) => None,
                Some(v) => Some(
                    v.as_str()
                        .ok_or_else(|| format!("{key}.fan_mode must be a string or null"))?
                        .to_string(),
                ),
            };
            Ok(SceneAction {
                perf_mode,
                fan_mode,
            })
        }
        let enabled = req
            .get("enabled")
            .and_then(|v| v.as_bool())
            .ok_or_else(|| "missing boolean 'enabled'".to_string())?;
        let cfg = SceneConfig {
            enabled,
            ac: parse_action(req, "ac")?,
            battery: parse_action(req, "battery")?,
            schedules: match req.get("schedules") {
                None => Vec::new(),
                Some(v) => serde_json::from_value::<Vec<ScheduleRule>>(v.clone())
                    .map_err(|e| format!("invalid 'schedules': {e}"))?,
            },
            processes: match req.get("processes") {
                None => Vec::new(),
                Some(v) => serde_json::from_value::<Vec<ProcessRule>>(v.clone())
                    .map_err(|e| format!("invalid 'processes': {e}"))?,
            },
        };
        validate_scene_config(&cfg)?;
        Ok(cfg)
    }

    pub fn parse_kb_backlight(req: &Value) -> Result<u8, String> {
        let level = req
            .get("level")
            .and_then(|v| v.as_u64())
            .ok_or_else(|| "missing integer 'level' (0..=2)".to_string())?;
        let level = u8::try_from(level).map_err(|_| "level out of u8 range".to_string())?;
        mm_core::kbbl::validate_kb_backlight(level)?;
        Ok(level)
    }

    /// Validate a `set` command before touching firmware. Never defaults a
    /// missing/invalid value to 0, and only allows documented mode values.
    pub fn parse_set(req: &Value) -> Result<(&'static str, u8), String> {
        let target = req
            .get("target")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "missing 'target'".to_string())?;
        let value = req
            .get("value")
            .and_then(|v| v.as_u64())
            .ok_or_else(|| "missing or non-integer 'value'".to_string())?;
        let value = u8::try_from(value).map_err(|_| format!("value out of range: {value}"))?;
        match target {
            "perf_mode" if value == 1 || value == 2 => Ok(("perf_mode", value)),
            "perf_mode" => Err(format!("perf_mode must be 1 or 2 (got {value})")),
            "win_lock" | "fn_lock" | "copilot_lock" | "turbo" if value <= 1 => {
                Ok((target_str(target), value))
            }
            "win_lock" | "fn_lock" | "copilot_lock" | "turbo" => {
                Err(format!("{target} must be 0 or 1 (got {value})"))
            }
            _ => Err(format!("unknown target: {target}")),
        }
    }

    fn target_str(t: &str) -> &'static str {
        match t {
            "win_lock" => "win_lock",
            "fn_lock" => "fn_lock",
            "copilot_lock" => "copilot_lock",
            "turbo" => "turbo",
            _ => unreachable!(),
        }
    }

    pub fn error_value(msg: impl Into<String>) -> Value {
        json!({"ok": false, "error": msg.into()})
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn set_validation_rejects_bad_values() {
            assert!(parse_set(&json!({"target":"perf_mode","value":1})).is_ok());
            assert!(parse_set(&json!({"target":"perf_mode","value":2})).is_ok());
            for bad in [
                json!({"target":"perf_mode"}),
                json!({"target":"perf_mode","value":0}),
                json!({"target":"perf_mode","value":3}),
                json!({"target":"perf_mode","value":"1"}),
                json!({"target":"perf_mode","value":256}),
                json!({"target":"fn_lock","value":2}),
                json!({"target":"turbo"}),
                json!({"target":"keyboard_light","value":1}),
                json!({}),
            ] {
                assert!(parse_set(&bad).is_err(), "should reject {bad}");
            }
        }

        #[test]
        fn fan_and_battery_validation() {
            assert!(parse_fan_control(&serde_json::json!({"mode":"auto"})).is_ok());
            assert!(parse_fan_control(&serde_json::json!({"mode":"manual","pwm":50})).is_ok());
            assert!(parse_fan_control(&serde_json::json!({"mode":"manual","pwm":5})).is_err());
            assert!(parse_fan_control(&serde_json::json!({"mode":"quiet"})).is_ok());
            assert!(parse_fan_control(&serde_json::json!({"mode":"bogus"})).is_err());
            assert!(parse_battery_set(&serde_json::json!({"enabled":true,"lower":80})).unwrap() == Some((true, 80, 100)));
            assert!(parse_battery_set(&serde_json::json!({"enabled":false})).unwrap().is_none());
            assert!(parse_battery_set(&serde_json::json!({"enabled":true,"lower":10})).is_err());
            assert!(is_write_cmd("fan_set") && is_write_cmd("battery_set") && is_write_cmd("set"));
            assert!(is_write_cmd("kb_light_set"));
            assert!(!is_write_cmd("state"));
            assert!(parse_kb_backlight(&serde_json::json!({"level": 0})).is_ok());
            assert!(parse_kb_backlight(&serde_json::json!({"level": 2})).is_ok());
            assert!(parse_kb_backlight(&serde_json::json!({"level": 3})).is_err());
            assert!(parse_kb_backlight(&serde_json::json!({"level": "1"})).is_err());
            assert!(parse_kb_backlight(&serde_json::json!({})).is_err());
        }

        #[test]
        fn scene_validation() {
            let ok = json!({
                "cmd": "scene_set",
                "enabled": true,
                "ac": {"perf_mode": 2, "fan_mode": "performance"},
                "battery": {"perf_mode": 1, "fan_mode": "quiet"}
            });
            let cfg = parse_scene(&ok).unwrap();
            assert!(cfg.enabled);
            assert_eq!(cfg.ac.perf_mode, Some(2));
            assert_eq!(cfg.battery.fan_mode.as_deref(), Some("quiet"));

            // null / omitted fields mean "leave that knob untouched"
            let keep = json!({
                "enabled": false,
                "ac": {"perf_mode": null, "fan_mode": null},
                "battery": {}
            });
            let cfg = parse_scene(&keep).unwrap();
            assert!(!cfg.enabled);
            assert!(cfg.ac.perf_mode.is_none() && cfg.ac.fan_mode.is_none());
            assert!(cfg.battery.perf_mode.is_none() && cfg.battery.fan_mode.is_none());

            for bad in [
                json!({"ac": {"perf_mode": 1}, "battery": {}}),
                json!({"enabled": true, "ac": {"perf_mode": 3}, "battery": {}}),
                json!({"enabled": true, "ac": {"perf_mode": "2"}, "battery": {}}),
                json!({"enabled": true, "ac": {"fan_mode": "manual"}, "battery": {}}),
                json!({"enabled": true, "ac": {"fan_mode": 1}, "battery": {}}),
                json!({"enabled": "yes", "ac": {}, "battery": {}}),
                json!({"enabled": true, "ac": {}}),
                json!({"enabled": true, "ac": [], "battery": {}}),
            ] {
                assert!(parse_scene(&bad).is_err(), "should reject {bad}");
            }
            assert!(is_write_cmd("scene_set"));
        }

        #[test]
        fn scene_rules_parse_and_validate() {
            let ok = json!({
                "enabled": true,
                "ac": {},
                "battery": {},
                "schedules": [{
                    "days": 0x1F, "start": "22:00", "end": "07:00",
                    "action": {"perf_mode": 1, "fan_mode": "quiet"}
                }],
                "processes": [{
                    "process": "game.exe",
                    "action": {"perf_mode": 2, "fan_mode": "performance"}
                }]
            });
            let cfg = parse_scene(&ok).unwrap();
            assert_eq!(cfg.schedules.len(), 1);
            assert_eq!(cfg.processes.len(), 1);
            // `enabled` defaults to true when omitted in a rule object.
            assert!(cfg.schedules[0].enabled && cfg.processes[0].enabled);
            assert!(validate_scene_config(&cfg).is_ok());

            let bad_days = json!({
                "enabled": true, "ac": {}, "battery": {},
                "schedules": [{"days": 0, "start": "22:00", "end": "07:00", "action": {}}]
            });
            assert!(parse_scene(&bad_days).is_err());

            let bad_process = json!({
                "enabled": true, "ac": {}, "battery": {},
                "processes": [{"process": "C:\\game.exe", "action": {}}]
            });
            assert!(parse_scene(&bad_process).is_err());
        }
    }
}

#[cfg(windows)]
mod svc {
    use std::io::{BufRead, BufReader, Write};
    use std::net::{TcpListener, TcpStream};
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    use serde_json::{json, Value};
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::NetworkManagement::IpHelper::{
        GetExtendedTcpTable, MIB_TCPTABLE_OWNER_PID, TCP_TABLE_OWNER_PID_CONNECTIONS,
    };
    use windows::Win32::Networking::WinSock::AF_INET;
    use windows::Win32::Security::{
        GetSidSubAuthority, GetSidSubAuthorityCount, TokenIntegrityLevel, TOKEN_MANDATORY_LABEL,
        TOKEN_QUERY,
    };
    use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
    use windows::Win32::System::Threading::{
        OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    use mm_core::sensors::CpuSampler;
    use mm_core::automation::{
        resolve_automation, validate_scene_config, PowerDebounce, SceneAction, SceneConfig,
    };
    use mm_core::battery::{BatteryHealth, BatterySensor};
    use mm_core::fan_curve::{
        curve_pwm_at, should_fallback_to_auto, FanControl, FAN_TICK_INTERVAL_SECS,
    };
    use mm_core::kbbl::KbBacklight;
    use mm_core::monitor::{
        AlertEvent, AlertInput, AlertTracker, ChargeStats, HistoryBuffer, HistorySample,
        HISTORY_INTERVAL_SECS, HISTORY_MAX_SAMPLES,
    };
    use mm_core::pm2::{BatteryLimit, Inpoutx64, Pm2};
    use mm_core::state::SystemState;
    use mm_core::thermal::ThermalSensor;
    use mm_core::wmi::OemWmi;

    use crate::proto;

    pub const SERVICE_NAME: &str = "mmd";
    pub const DISPLAY_NAME: &str = "Mechrevo Next Control Daemon";
    pub const PORT: u16 = 47321;

    pub fn listen_port() -> u16 {
        std::env::var("MMD_PORT")
            .ok()
            .and_then(|s| s.parse::<u16>().ok())
            .filter(|p| *p > 0)
            .unwrap_or(PORT)
    }

    const MAX_LINE_LEN: usize = 64 * 1024;
    const MAX_CONNECTIONS: usize = 32;

    struct FanBatteryController {
        pm2: Option<Pm2<Inpoutx64>>,
        fan_control: FanControl,
        fan_fallback: Option<String>,
        last_fan_tick: Instant,
        last_temp_c: Option<f32>,
        last_temp_at: Option<Instant>,
        battery_cache: Option<BatteryLimit>,
        last_battery_read: Instant,
        kbbl: Option<KbBacklight>,
    }

    impl FanBatteryController {
        fn new() -> Self {
            let pm2 = if std::env::var_os("MMD_NO_PM2").is_some() {
                // Testing aid: run a second (development) daemon without touching PMC2,
                // which must never be accessed concurrently by two processes.
                log_error("pm2 disabled by MMD_NO_PM2");
                None
            } else {
                match Pm2::open() {
                Ok(mut p) => {
                    // Startup safety net: never assume EC is in auto fan mode.
                    // If a previous mmd instance was killed (Task Manager / power
                    // loss of the process), D6 manual PWM persists in the EC.
                    // Always hand control back to firmware on daemon startup and
                    // verify by observing RPM settling / free to change.
                    match p.restore_auto() {
                        Ok(()) => log_error("startup safety: D5 10 sent (fans handed back to EC auto)"),
                        Err(e) => log_error(&format!("startup safety: D5 10 failed: {e:#}")),
                    }
                    Some(p)
                }
                Err(e) => {
                    log_error(&format!("pm2 open failed: {e:#}"));
                    None
                }
                }
            };
            Self {
                pm2,
                fan_control: FanControl::Auto,
                fan_fallback: None,
                last_fan_tick: Instant::now() - Duration::from_secs(FAN_TICK_INTERVAL_SECS),
                last_temp_c: None,
                last_temp_at: None,
                battery_cache: None,
                last_battery_read: Instant::now() - Duration::from_secs(10),
                kbbl: match KbBacklight::open() {
                    Ok(k) => Some(k),
                    Err(e) => {
                        log_error(&format!("kbbl H2RAM open failed: {e:#}"));
                        None
                    }
                },
            }
        }

        fn force_restore_auto_best_effort(&mut self, reason: &str) {
            if let Some(pm2) = self.pm2.as_mut() {
                for attempt in 1..=3 {
                    match pm2.restore_auto() {
                        Ok(()) => {
                            log_error(&format!("{reason}: D5 10 sent on attempt {attempt}"));
                            break;
                        }
                        Err(e) => {
                            log_error(&format!("{reason}: D5 10 attempt {attempt} failed: {e:#}"));
                            std::thread::sleep(Duration::from_millis(50));
                        }
                    }
                }
            }
            self.fan_control = FanControl::Auto;
        }


        fn mode_label(&self) -> &'static str {
            match &self.fan_control {
                FanControl::Auto => "auto",
                FanControl::Fixed { .. } => "manual",
                FanControl::Curve { points } => {
                    let preset_labels = [
                        ("quiet", mm_core::fan_curve::preset_curve("quiet").unwrap()),
                        ("balanced", mm_core::fan_curve::preset_curve("balanced").unwrap()),
                        ("performance", mm_core::fan_curve::preset_curve("performance").unwrap()),
                    ];
                    for (name, p) in preset_labels {
                        if *points == p {
                            return name;
                        }
                    }
                    "custom"
                }
            }
        }

        fn target_pwm_for_temp(&self, temp_c: f32) -> Option<u8> {
            match &self.fan_control {
                FanControl::Auto => None,
                FanControl::Fixed { pwm } => Some(*pwm),
                FanControl::Curve { points } => Some(curve_pwm_at(points, temp_c)),
            }
        }

        fn apply_manual_now(&mut self, control: &FanControl, temp: Option<f32>) -> Result<(), String> {
            let Some(pm2) = self.pm2.as_mut() else {
                return Err("pm2 (inpoutx64) not available".into());
            };
            match control {
                FanControl::Auto => pm2.restore_auto().map_err(|e| format!("{e:#}")),
                FanControl::Fixed { pwm } => {
                    pm2.set_pwm_percent(*pwm).map_err(|e| format!("{e:#}"))
                }
                FanControl::Curve { .. } => {
                    let t = temp.ok_or_else(|| "temperature unavailable for curve".to_string())?;
                    let target = match control {
                        FanControl::Curve { points } => curve_pwm_at(points, t),
                        _ => unreachable!(),
                    };
                    pm2.set_pwm_percent(target).map_err(|e| format!("{e:#}"))
                }
            }
        }

        fn set_fan(&mut self, control: FanControl, thermal: Option<&ThermalSensor>) -> Result<(), String> {
            let temp = thermal.and_then(|ts| ts.hottest_celsius().ok().flatten());
            if let Some(t) = temp {
                self.last_temp_c = Some(t);
                self.last_temp_at = Some(Instant::now());
            }
            self.apply_manual_now(&control, temp)?;
            self.fan_control = control;
            self.fan_fallback = None;
            self.last_fan_tick = Instant::now();
            Ok(())
        }

        fn set_battery(&mut self, parsed: Option<(bool, u8, u8)>) -> Result<BatteryLimit, String> {
            let Some(pm2) = self.pm2.as_mut() else {
                return Err("pm2 (inpoutx64) not available".into());
            };
            let res = match parsed {
                None => pm2.disable_battery_limit(),
                Some((en, lo, hi)) => pm2.set_battery_limit(en, lo, hi),
            };
            match res {
                Ok(b) => {
                    self.battery_cache = Some(b);
                    self.last_battery_read = Instant::now();
                    Ok(b)
                }
                Err(e) => {
                    if let Ok(cur) = pm2.read_battery_limit() {
                        self.battery_cache = Some(cur);
                    }
                    Err(format!("{e:#}"))
                }
            }
        }

        fn fallback_to_auto(&mut self, reason: String) {
            self.force_restore_auto_best_effort("fan fallback");
            self.fan_fallback = Some(reason.clone());
            log_error(&format!("fan control reverted to EC auto: {reason}"));
        }

        fn tick(&mut self, thermal: Option<&ThermalSensor>) {
            if self.last_temp_at.map(|t| t.elapsed() >= Duration::from_secs(1)).unwrap_or(true) {
                if let Some(ts) = thermal {
                    if let Ok(Some(t)) = ts.hottest_celsius() {
                        self.last_temp_c = Some(t);
                        self.last_temp_at = Some(Instant::now());
                    }
                }
            }

            if !matches!(self.fan_control, FanControl::Auto) {
                let age = self
                    .last_temp_at
                    .map(|t| t.elapsed().as_secs_f64())
                    .unwrap_or(999.0);
                if let Some(reason) = should_fallback_to_auto(self.last_temp_c, age) {
                    self.fallback_to_auto(reason.to_string());
                } else if self.last_fan_tick.elapsed() >= Duration::from_secs(FAN_TICK_INTERVAL_SECS) {
                    let target = self.last_temp_c.and_then(|t| self.target_pwm_for_temp(t));
                    if let (Some(pm2), Some(pwm)) = (self.pm2.as_mut(), target) {
                        if let Err(e) = pm2.set_pwm_percent(pwm) {
                            self.fallback_to_auto(format!("fan write failed: {e:#}"));
                        } else {
                            self.last_fan_tick = Instant::now();
                        }
                    }
                }
            }

            if self.pm2.is_some() && self.last_battery_read.elapsed() >= Duration::from_secs(5) {
                if let Ok(b) = self.pm2.as_mut().unwrap().read_battery_limit() {
                    self.battery_cache = Some(b);
                }
                self.last_battery_read = Instant::now();
            }
        }

        fn attach_to_json(&self, v: &mut Value) {
            if let Value::Object(ref mut m) = v {
                m.insert("fan_mode".into(), Value::String(self.mode_label().to_string()));
                let pwm = match self.fan_control {
                    FanControl::Fixed { pwm } => Some(pwm),
                    _ => None,
                };
                m.insert(
                    "fan_pwm".into(),
                    pwm.map(|p| json!(p)).unwrap_or(Value::Null),
                );
                m.insert(
                    "fan_fallback".into(),
                    self.fan_fallback
                        .as_ref()
                        .map(|s| Value::String(s.clone()))
                        .unwrap_or(Value::Null),
                );
                m.insert("pm2_ok".into(), Value::Bool(self.pm2.is_some()));
                m.insert(
                    "battery_limit".into(),
                    serde_json::to_value(&self.battery_cache).unwrap_or(Value::Null),
                );
                let kb_level = self.kbbl.as_ref().and_then(|k| k.read_level().ok());
                m.insert(
                    "kb_backlight".into(),
                    kb_level.map(|v| json!(v)).unwrap_or(Value::Null),
                );
                m.insert("kb_backlight_ok".into(), Value::Bool(self.kbbl.is_some()));
            }
        }
    }

    impl Drop for FanBatteryController {
        fn drop(&mut self) {
            if !matches!(self.fan_control, FanControl::Auto) {
                self.force_restore_auto_best_effort("drop safety");
            }
            // Battery charge limit is intentional persistent EC state: never reset on exit.
        }
    }

    fn data_dir() -> PathBuf {
        if let Ok(d) = std::env::var("MMD_DATA_DIR") {
            if !d.is_empty() {
                return PathBuf::from(d);
            }
        }
        PathBuf::from(r"C:\ProgramData\MechrevoNext")
    }

    fn load_json<T: serde::de::DeserializeOwned>(path: &Path) -> Option<T> {
        let txt = std::fs::read_to_string(path).ok()?;
        serde_json::from_str(&txt).ok()
    }

    fn save_json<T: serde::Serialize>(path: &Path, value: &T) -> bool {
        let Ok(txt) = serde_json::to_string_pretty(value) else {
            return false;
        };
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let tmp = path.with_extension("tmp");
        if std::fs::write(&tmp, txt).is_err() {
            return false;
        }
        std::fs::rename(&tmp, path).is_ok()
    }

    fn unix_now() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
    }

    fn local_time() -> (String, String) {
        unsafe {
            let st = windows::Win32::System::SystemInformation::GetLocalTime();
            (
                format!("{:04}-{:02}-{:02}", st.wYear, st.wMonth, st.wDay),
                format!("{:02}:{:02}:{:02}", st.wHour, st.wMinute, st.wSecond),
            )
        }
    }

    fn local_date() -> String {
        local_time().0
    }

    /// (weekday with Monday = 0, minute of day) in local time.
    fn local_clock() -> (u8, u16) {
        unsafe {
            let st = windows::Win32::System::SystemInformation::GetLocalTime();
            let weekday = ((st.wDayOfWeek + 6) % 7) as u8;
            let minute = (st.wHour as u16) * 60 + st.wMinute as u16;
            (weekday, minute)
        }
    }

    /// Snapshot of running executable names via Toolhelp (cheap, no WMI).
    fn running_processes() -> Vec<String> {
        use windows::Win32::System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
            TH32CS_SNAPPROCESS,
        };
        let mut out = Vec::new();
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
                    let len = pe
                        .szExeFile
                        .iter()
                        .position(|&c| c == 0)
                        .unwrap_or(pe.szExeFile.len());
                    if len > 0 {
                        out.push(String::from_utf16_lossy(&pe.szExeFile[..len]));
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

    fn round1(v: f32) -> f32 {
        (v * 10.0).round() / 10.0
    }

    fn describe_scene_action(a: &SceneAction) -> String {
        let mut parts = Vec::new();
        if let Some(m) = a.perf_mode {
            parts.push(if m == 2 { "高性能模式" } else { "标准模式" }.to_string());
        }
        if let Some(f) = a.fan_mode.as_deref() {
            parts.push(format!(
                "风扇 {}",
                match f {
                    "auto" => "自动",
                    "quiet" => "静音",
                    "balanced" => "均衡",
                    "performance" => "高性能",
                    other => other,
                }
            ));
        }
        if parts.is_empty() {
            "不执行任何操作".into()
        } else {
            parts.join(" + ")
        }
    }

    struct Runtime {
        wmi: Option<OemWmi>,
        thermal: Option<ThermalSensor>,
        cpu: CpuSampler,
        ctrl: FanBatteryController,
        batt: Option<BatterySensor>,
        last_batt: Option<(f32, bool, bool, f32, Instant)>,
        health: Option<BatteryHealth>,
        last_health_at: Option<Instant>,
        stats: ChargeStats,
        stats_dirty: bool,
        last_stats_save: Instant,
        last_stats_tick: Instant,
        history: HistoryBuffer,
        alerts: AlertTracker,
        alerts_dirty: bool,
        scene: SceneConfig,
        scene_debounce: PowerDebounce,
        auto_applied_key: Option<String>,
        auto_running: Vec<String>,
        last_proc_scan: Instant,
        scene_last_ac: Option<bool>,
        scene_last_trigger: Option<String>,
        scene_last_applied_at: Option<String>,
        scene_last_result: Option<String>,
        scene_last_error: Option<String>,
        last_monitor_at: Instant,
        last_scene_check: Instant,
        last_idle_sample: Instant,
    }

    impl Runtime {
        fn new() -> Self {
            let wmi = match OemWmi::connect() {
                Ok(w) => Some(w),
                Err(e) => {
                    log_error(&format!("OemWmi connect failed: {e:#}"));
                    None
                }
            };
            let thermal = ThermalSensor::new().ok();
            let ctrl = FanBatteryController::new();
            let batt = BatterySensor::new().ok();
            let now = Instant::now();
            let dir = data_dir();
            let today = local_date();
            let stats: ChargeStats = load_json(&dir.join("battery_stats.json"))
                .filter(|s: &ChargeStats| {
                    s.total_charged_wh.is_finite()
                        && s.total_discharged_wh.is_finite()
                        && s.total_charged_wh >= 0.0
                        && s.total_discharged_wh >= 0.0
                })
                .unwrap_or_else(|| ChargeStats::new(&today));
            let mut alerts = AlertTracker::new();
            if let Some(events) = load_json::<Vec<AlertEvent>>(&dir.join("alerts.json")) {
                alerts.load_events(events);
            }
            let scene = load_json::<SceneConfig>(&dir.join("scenes.json"))
                .filter(|c| validate_scene_config(c).is_ok())
                .unwrap_or_default();
            Self {
                wmi,
                thermal,
                cpu: CpuSampler::new(),
                ctrl,
                batt,
                last_batt: None,
                health: None,
                last_health_at: None,
                stats,
                stats_dirty: false,
                last_stats_save: now,
                last_stats_tick: now,
                history: HistoryBuffer::new(HISTORY_MAX_SAMPLES),
                alerts,
                alerts_dirty: false,
                scene,
                scene_debounce: PowerDebounce::default(),
                auto_applied_key: None,
                auto_running: Vec::new(),
                last_proc_scan: now - Duration::from_secs(10),
                scene_last_ac: None,
                scene_last_trigger: None,
                scene_last_applied_at: None,
                scene_last_result: None,
                scene_last_error: None,
                last_monitor_at: now - Duration::from_secs(HISTORY_INTERVAL_SECS),
                last_scene_check: now - Duration::from_secs(1),
                last_idle_sample: now - Duration::from_secs(1),
            }
        }

        fn refresh_battery(&mut self) {
            let need = self
                .last_batt
                .as_ref()
                .map(|b| b.4.elapsed() >= Duration::from_millis(900))
                .unwrap_or(true);
            if need {
                if let Some(bs) = self.batt.as_ref() {
                    if let Ok((pw, chg, dis, v)) = bs.sample() {
                        self.last_batt = Some((pw, chg, dis, v, Instant::now()));
                    }
                }
            }
        }

        fn save_stats(&mut self) {
            if save_json(&data_dir().join("battery_stats.json"), &self.stats.rounded()) {
                self.stats_dirty = false;
            }
            self.last_stats_save = Instant::now();
        }

        fn snapshot(&mut self) -> Value {
            let mut st = SystemState::collect(
                self.wmi.as_ref(),
                self.thermal.as_ref(),
                &mut self.cpu,
            );
            self.refresh_battery();
            if let Some((pw, chg, dis, v, _)) = self.last_batt.as_ref() {
                st.battery_power_w = Some(*pw);
                st.battery_voltage_v = Some(*v);
                st.battery_power_state = Some(if *dis {
                    "电池放电".to_string()
                } else if *chg {
                    "正在充电".to_string()
                } else {
                    "未充电 / 已限充".to_string()
                });
            }
            let mut v = serde_json::to_value(&st).unwrap_or(Value::Null);
            self.ctrl.attach_to_json(&mut v);
            if let Value::Object(ref mut m) = v {
                m.insert(
                    "battery_health".into(),
                    serde_json::to_value(&self.health).unwrap_or(Value::Null),
                );
                m.insert(
                    "battery_stats".into(),
                    serde_json::to_value(&self.stats.rounded()).unwrap_or(Value::Null),
                );
                m.insert(
                    "scene".into(),
                    serde_json::to_value(&self.scene).unwrap_or(Value::Null),
                );
                m.insert(
                    "automation".into(),
                    json!({
                        "enabled": self.scene.enabled,
                        "current_source": self.scene_last_ac.map(|a| if a { "ac" } else { "battery" }),
                        "trigger": self.scene_last_trigger,
                        "last_applied_at": self.scene_last_applied_at,
                        "last_result": self.scene_last_result,
                        "last_error": self.scene_last_error,
                    }),
                );
                m.insert(
                    "alerts".into(),
                    serde_json::to_value(&self.alerts.active).unwrap_or(Value::Null),
                );
                let recent_raises: Vec<AlertEvent> = self
                    .alerts
                    .events()
                    .into_iter()
                    .filter(|e| e.kind == "raise")
                    .rev()
                    .take(8)
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .collect();
                m.insert(
                    "recent_alert_events".into(),
                    serde_json::to_value(recent_raises).unwrap_or(Value::Null),
                );
                m.insert("history_interval_s".into(), json!(HISTORY_INTERVAL_SECS));
            }
            v
        }

        fn tick(&mut self) {
            self.ctrl.tick(self.thermal.as_ref());
            self.refresh_battery();

            let now = Instant::now();
            let dt = now.duration_since(self.last_stats_tick).as_secs_f64();
            self.last_stats_tick = now;
            if let Some((pw, chg, dis, _v, _at)) = self.last_batt {
                let today = local_date();
                self.stats.observe(&today, pw, chg, dis, dt);
                self.stats_dirty = true;
            }
            if self.stats_dirty && now.duration_since(self.last_stats_save) >= Duration::from_secs(30)
            {
                self.save_stats();
            }

            if self
                .last_health_at
                .map(|t| t.elapsed() >= Duration::from_secs(60))
                .unwrap_or(true)
            {
                if let Some(bs) = self.batt.as_ref() {
                    if let Ok(h) = bs.health() {
                        self.health = Some(h);
                    }
                }
                self.last_health_at = Some(now);
            }

            // Keep the delta-based CPU sampler warm even when idle.
            if self.last_idle_sample.elapsed() >= Duration::from_secs(1) {
                let _ = self.cpu.sample();
                self.last_idle_sample = now;
            }

            if self.last_scene_check.elapsed() >= Duration::from_secs(1) {
                self.last_scene_check = now;
                if let Some(p) = mm_core::sensors::power() {
                    self.automation_tick(p.ac_online, now);
                }
            }

            if self.last_monitor_at.elapsed() >= Duration::from_secs(HISTORY_INTERVAL_SECS) {
                self.last_monitor_at = now;
                self.monitor_tick();
            }
        }

        fn automation_tick(&mut self, ac: bool, now: Instant) {
            self.scene_last_ac = Some(ac);
            let stable = self.scene_debounce.observe(ac, now);
            if self.last_proc_scan.elapsed() >= Duration::from_secs(2) {
                self.auto_running = running_processes();
                self.last_proc_scan = now;
            }
            let (weekday, minute) = local_clock();
            let Some(target) = resolve_automation(
                &self.scene,
                weekday,
                minute,
                stable,
                &self.auto_running,
            ) else {
                self.auto_applied_key = None;
                return;
            };
            if self.auto_applied_key.as_deref() == Some(target.key.as_str()) {
                return;
            }
            let res = self.apply_scene_action(&target.action);
            self.auto_applied_key = Some(target.key);
            let (_, hms) = local_time();
            self.scene_last_applied_at = Some(hms);
            self.scene_last_trigger = Some(target.label.clone());
            let source = target.label;
            match res {
                Ok(()) => {
                    let desc = describe_scene_action(&target.action);
                    self.scene_last_result = Some(format!("{source} → {desc}"));
                    self.scene_last_error = None;
                    log_error(&format!("scene applied: {source} -> {desc}"));
                }
                Err(e) => {
                    self.scene_last_result = Some("应用失败".into());
                    self.scene_last_error = Some(e.clone());
                    log_error(&format!("scene apply failed ({source}): {e}"));
                }
            }
        }

        fn apply_scene_action(&mut self, action: &SceneAction) -> Result<(), String> {
            let mut errors = Vec::new();
            if let Some(mode) = action.perf_mode {
                match self.wmi.as_ref() {
                    Some(w) => {
                        let cur = w.perf_mode_code().ok();
                        if cur != Some(mode) {
                            if let Err(e) = w.set_perf_mode(mode) {
                                errors.push(format!("性能模式: {e:#}"));
                            }
                        }
                    }
                    None => errors.push("性能模式: 固件接口不可用".into()),
                }
            }
            if let Some(name) = action.fan_mode.as_deref() {
                if self.ctrl.mode_label() != name {
                    let control = if name == "auto" {
                        Some(FanControl::Auto)
                    } else {
                        mm_core::fan_curve::preset_curve(name)
                            .map(|points| FanControl::Curve { points })
                    };
                    match control {
                        Some(c) => {
                            if let Err(e) = self.ctrl.set_fan(c, self.thermal.as_ref()) {
                                errors.push(format!("风扇模式: {e}"));
                            }
                        }
                        None => errors.push(format!("风扇模式: 未知模式 {name}")),
                    }
                }
            }
            if errors.is_empty() {
                Ok(())
            } else {
                Err(errors.join("；"))
            }
        }

        fn monitor_tick(&mut self) {
            let temp = self.ctrl.last_temp_c;
            let (fan1, fan2) = match self.wmi.as_ref() {
                Some(w) => (w.fan_rpm(0).ok(), w.fan_rpm(1).ok()),
                None => (None, None),
            };
            let cpu = self.cpu.sample();
            let power = self.last_batt.map(|b| b.0);
            let now_secs = unix_now();
            self.history.push(HistorySample {
                t: now_secs,
                temp_c: temp.map(round1),
                fan1,
                fan2,
                cpu_pct: cpu.map(round1),
                power_w: power.map(round1),
            });
            self.evaluate_alerts(fan1, fan2, now_secs);
        }

        fn evaluate_alerts(&mut self, fan1: Option<u16>, fan2: Option<u16>, now: u64) {
            let power = mm_core::sensors::power();
            let pct = power.as_ref().map(|p| p.battery_percent).unwrap_or(0);
            let charging = power.as_ref().map(|p| p.charging).unwrap_or(false);
            let (limit_enabled, limit_lower) = match self.ctrl.battery_cache {
                Some(b) => (b.enabled, b.lower),
                None => (false, 0),
            };
            let input = AlertInput {
                temp_c: self.ctrl.last_temp_c,
                fan_mode: self.ctrl.mode_label().to_string(),
                fan1,
                fan2,
                fan_fallback: self.ctrl.fan_fallback.clone(),
                battery_limit_enabled: limit_enabled,
                battery_limit_lower: limit_lower,
                battery_pct: pct,
                charging,
                power_w: self.last_batt.map(|b| b.0),
            };
            let events = self.alerts.evaluate(&input, now);
            if !events.is_empty() {
                for ev in &events {
                    log_error(&format!("alert {} [{}]: {}", ev.kind, ev.id, ev.text));
                }
                self.alerts_dirty = true;
                if save_json(&data_dir().join("alerts.json"), &self.alerts.events()) {
                    self.alerts_dirty = false;
                }
            }
        }

        fn finish(&mut self, result: Result<(), String>) -> Value {
            self.ctrl.tick(self.thermal.as_ref());
            let mut v = self.snapshot();
            if let Value::Object(ref mut m) = v {
                m.insert("ok".into(), Value::Bool(result.is_ok()));
                if let Err(e) = result {
                    m.insert("error".into(), Value::String(e));
                }
            }
            v
        }

        fn handle(&mut self, req: &Value, trusted_writer: bool) -> Value {
            let cmd = req.get("cmd").and_then(|v| v.as_str()).unwrap_or("");
            match cmd {
                "ping" => json!({"ok": true, "pong": true}),
                "state" => {
                    self.ctrl.tick(self.thermal.as_ref());
                    let mut v = self.snapshot();
                    if let Value::Object(ref mut m) = v {
                        m.insert("ok".into(), Value::Bool(true));
                    }
                    v
                }
                "history" => json!({
                    "ok": true,
                    "interval_s": HISTORY_INTERVAL_SECS,
                    "samples": self.history.samples(),
                    "alert_events": self.alerts.events(),
                }),
                "scene_set" => {
                    if !trusted_writer {
                        return proto::error_value(
                            "scene_set denied: client process is not at Medium+ integrity level",
                        );
                    }
                    let cfg = match proto::parse_scene(req) {
                        Ok(c) => c,
                        Err(e) => return proto::error_value(e),
                    };
                    let mut cfg = cfg;
                    if req.get("schedules").is_none() {
                        cfg.schedules = self.scene.schedules.clone();
                    }
                    if req.get("processes").is_none() {
                        cfg.processes = self.scene.processes.clone();
                    }
                    if let Err(e) = validate_scene_config(&cfg) {
                        return proto::error_value(e);
                    }
                    self.scene = cfg;
                    let saved = save_json(&data_dir().join("scenes.json"), &self.scene);
                    self.scene_debounce.reset();
                    self.auto_applied_key = None;
                    self.scene_last_trigger = None;
                    self.scene_last_result = None;
                    self.scene_last_error = None;
                    let mut v = self.snapshot();
                    if let Value::Object(ref mut m) = v {
                        m.insert("ok".into(), Value::Bool(saved));
                        if !saved {
                            m.insert(
                                "error".into(),
                                Value::String("场景配置保存失败（scenes.json）".into()),
                            );
                        }
                    }
                    v
                }
                "fan_set" => {
                    if !trusted_writer {
                        return proto::error_value(
                            "fan_set denied: client process is not at Medium+ integrity level",
                        );
                    }
                    let parsed = match proto::parse_fan_control(req) {
                        Ok(c) => c,
                        Err(e) => return proto::error_value(e),
                    };
                    let result = self.ctrl.set_fan(parsed, self.thermal.as_ref());
                    self.finish(result)
                }
                "battery_set" => {
                    if !trusted_writer {
                        return proto::error_value(
                            "battery_set denied: client process is not at Medium+ integrity level",
                        );
                    }
                    let parsed = match proto::parse_battery_set(req) {
                        Ok(p) => p,
                        Err(e) => return proto::error_value(e),
                    };
                    let result = self.ctrl.set_battery(parsed).map(|_| ());
                    self.finish(result)
                }
                "kb_light_set" => {
                    if !trusted_writer {
                        return proto::error_value(
                            "kb_light_set denied: client process is not at Medium+ integrity level",
                        );
                    }
                    let level = match proto::parse_kb_backlight(req) {
                        Ok(l) => l,
                        Err(e) => return proto::error_value(e),
                    };
                    let result = match self.ctrl.kbbl.as_mut() {
                        Some(k) => k
                            .set_level(level)
                            .map(|_| ())
                            .map_err(|e| format!("{e:#}")),
                        None => Err("kb_backlight H2RAM channel not available".to_string()),
                    };
                    self.finish(result)
                }
                "set" => {
                    let parsed = match proto::parse_set(req) {
                        Ok(p) => p,
                        Err(e) => return proto::error_value(e),
                    };
                    if !trusted_writer {
                        return proto::error_value(
                            "set denied: client process is not at Medium+ integrity level",
                        );
                    }
                    let (target, value) = parsed;
                    let r = {
                        let Some(w) = self.wmi.as_ref() else {
                            return json!({"ok": false, "error": "wmi not available"});
                        };
                        match target {
                            "perf_mode" => w.set_perf_mode(value),
                            "win_lock" => w.set_win_lock(value != 0),
                            "fn_lock" => w.set_fn_lock(value != 0),
                            "copilot_lock" => w.set_copilot_lock(value != 0),
                            "turbo" => w.set_turbo_state(value != 0),
                            _ => return proto::error_value(format!("unknown target: {target}")),
                        }
                    };
                    if r.is_ok() {
                        self.ctrl.tick(self.thermal.as_ref());
                    }
                    let mut v = self.snapshot();
                    if let Value::Object(ref mut m) = v {
                        m.insert("ok".into(), Value::Bool(r.is_ok()));
                        if let Err(e) = r {
                            m.insert("error".into(), Value::String(format!("{e:#}")));
                        }
                    }
                    v
                }
                _ => proto::error_value(format!("unknown cmd: {cmd}")),
            }
        }
    }

    impl Drop for Runtime {
        fn drop(&mut self) {
            if self.stats_dirty {
                let _ = save_json(
                    &data_dir().join("battery_stats.json"),
                    &self.stats.rounded(),
                );
            }
            if self.alerts_dirty {
                let _ = save_json(&data_dir().join("alerts.json"), &self.alerts.events());
            }
        }
    }

    pub fn log_error(msg: &str) {
        eprintln!("mmd: {msg}");
        let dir = std::path::Path::new(r"C:\ProgramData\MechrevoNext");
        let _ = std::fs::create_dir_all(dir);
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("mmd.log")) {
            use std::io::Write;
            let _ = writeln!(f, "{msg}");
        }
    }

    fn is_medium_or_higher_client(pid: u32) -> bool {
        unsafe {
            let mut sess = 0u32;
            if ProcessIdToSessionId(pid, &mut sess).is_err() {
                return false;
            }
            let Ok(hproc) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
                return false;
            };
            let proc_guard = HandleGuard(hproc);
            let mut htok = HANDLE::default();
            if OpenProcessToken(proc_guard.0, TOKEN_QUERY, &mut htok).is_err() {
                return false;
            }
            let tok_guard = HandleGuard(htok);
            let mut len = 0u32;
            let _ = windows::Win32::Security::GetTokenInformation(
                tok_guard.0, TokenIntegrityLevel, None, 0, &mut len,
            );
            if len == 0 {
                return false;
            }
            let mut buf = vec![0u8; len as usize];
            if windows::Win32::Security::GetTokenInformation(
                tok_guard.0,
                TokenIntegrityLevel,
                Some(buf.as_mut_ptr() as *mut _),
                len,
                &mut len,
            )
            .is_err()
            {
                return false;
            }
            let label = &*(buf.as_ptr() as *const TOKEN_MANDATORY_LABEL);
            let psid = label.Label.Sid;
            if psid.0.is_null() {
                return false;
            }
            let count = *GetSidSubAuthorityCount(psid);
            if count == 0 {
                return false;
            }
            let rid = *GetSidSubAuthority(psid, (count - 1) as u32);
            const SECURITY_MANDATORY_MEDIUM_RID_U32: u32 = 8192;
            rid >= SECURITY_MANDATORY_MEDIUM_RID_U32
        }
    }

    struct HandleGuard(HANDLE);
    impl Drop for HandleGuard {
        fn drop(&mut self) {
            let _ = unsafe { CloseHandle(self.0) };
        }
    }

    fn client_pid_for_stream(stream: &TcpStream) -> Option<u32> {
        let local = stream.local_addr().ok()?;
        let peer = stream.peer_addr().ok()?;
        unsafe {
            let mut size = 0u32;
            let rc = GetExtendedTcpTable(
                None,
                &mut size,
                false,
                AF_INET.0 as u32,
                TCP_TABLE_OWNER_PID_CONNECTIONS,
                0,
            );
            if rc != 122 || size == 0 {
                return None;
            }
            let mut buf = vec![0u8; size as usize];
            let rc = GetExtendedTcpTable(
                Some(buf.as_mut_ptr() as *mut _),
                &mut size,
                false,
                AF_INET.0 as u32,
                TCP_TABLE_OWNER_PID_CONNECTIONS,
                0,
            );
            if rc != 0 || size < std::mem::size_of::<MIB_TCPTABLE_OWNER_PID>() as u32 {
                return None;
            }
            // MIB_TCPTABLE_OWNER_PID starts with DWORD dwNumEntries followed by the array.
            let num = *(buf.as_ptr() as *const u32) as usize;
            let rows = buf.as_ptr()
                .add(std::mem::size_of::<u32>())
                as *const windows::Win32::NetworkManagement::IpHelper::MIB_TCPROW_OWNER_PID;
            for i in 0..num {
                let row = &*rows.add(i);
                let lport = u16::from_be(row.dwLocalPort as u16);
                let rport = u16::from_be(row.dwRemotePort as u16);
                if lport == local.port() && rport == peer.port() {
                    return Some(row.dwOwningPid);
                }
            }
        }
        None
    }

    /// A client may issue hardware writes only if its process token has at
    /// least Medium integrity (blocks browser sandboxes, AppContainer/UWP apps
    /// and Low-IL processes from driving the SYSTEM service). Local admin/user
    /// shells (`mmui`, `mmctl`, PowerShell) naturally qualify.
    fn is_trusted_client(stream: &TcpStream) -> bool {
        let Some(pid) = client_pid_for_stream(stream) else {
            return false;
        };
        is_medium_or_higher_client(pid)
    }

    enum Job {
        Req {
            req: Value,
            trusted_writer: bool,
            reply: std::sync::mpsc::SyncSender<Value>,
        },
    }

    enum ReadEvent {
        Line(String),
        Timeout,
        Eof,
        Stopped,
    }

    fn read_line_bounded(reader: &mut BufReader<TcpStream>, stop: &AtomicBool) -> std::io::Result<ReadEvent> {
        let mut buf = Vec::with_capacity(256);
        loop {
            if stop.load(Ordering::Relaxed) {
                return Ok(ReadEvent::Stopped);
            }
            match reader.fill_buf() {
                Ok(slice) => {
                    if slice.is_empty() {
                        if buf.is_empty() {
                            return Ok(ReadEvent::Eof);
                        }
                        return String::from_utf8(buf)
                            .map(ReadEvent::Line)
                            .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidData, "invalid utf-8"));
                    }
                    if let Some(pos) = slice.iter().position(|&b| b == b'\n') {
                        if buf.len() + pos > MAX_LINE_LEN {
                            reader.consume(pos + 1);
                            return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "line too long"));
                        }
                        buf.extend_from_slice(&slice[..pos]);
                        reader.consume(pos + 1);
                        return String::from_utf8(buf)
                            .map(ReadEvent::Line)
                            .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidData, "invalid utf-8"));
                    } else {
                        if buf.len() + slice.len() > MAX_LINE_LEN {
                            return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "line too long"));
                        }
                        buf.extend_from_slice(slice);
                        let n = slice.len();
                        reader.consume(n);
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock || e.kind() == std::io::ErrorKind::TimedOut => {
                    if !buf.is_empty() {
                        // Partial line in flight: keep accumulating after brief backoff.
                        std::thread::sleep(Duration::from_millis(20));
                        continue;
                    }
                    std::thread::sleep(Duration::from_millis(20));
                    return Ok(ReadEvent::Timeout);
                }
                Err(e) => return Err(e),
            }
        }
    }

    fn serve_conn(stream: TcpStream, tx: std::sync::mpsc::Sender<Job>, stop: Arc<AtomicBool>) {
        let mut writer_checked: Option<bool> = None;
        let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
        let Ok(reader_sock) = stream.try_clone() else { return };
        let mut reader = BufReader::new(reader_sock);
        let mut out = stream;
        loop {
            let line = match read_line_bounded(&mut reader, &stop) {
                Ok(ReadEvent::Stopped | ReadEvent::Eof) => break,
                Ok(ReadEvent::Timeout) => {
                    continue;
                }
                Ok(ReadEvent::Line(s)) => s,
                Err(_) => break,
            };
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let req: Value = match serde_json::from_str(line) {
                Ok(v) => v,
                Err(_) => {
                    let _ = out.write_all(b"{\"ok\":false,\"error\":\"invalid json\"}\n");
                    let _ = out.flush();
                    continue;
                }
            };
            let (rtx, rrx) = std::sync::mpsc::sync_channel::<Value>(1);
            let cmd_name = req.get("cmd").and_then(|c| c.as_str()).unwrap_or("");
            let trusted_writer = if proto::is_write_cmd(cmd_name) {
                *writer_checked.get_or_insert_with(|| {
                    is_trusted_client(&out)
                })
            } else {
                false
            };
            if tx.send(Job::Req { req, trusted_writer, reply: rtx }).is_err() {
                break;
            }
            let start = Instant::now();
            let resp = loop {
                match rrx.recv_timeout(Duration::from_millis(200)) {
                    Ok(v) => break v,
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                        if stop.load(Ordering::Relaxed) || start.elapsed() >= Duration::from_secs(20) {
                            break proto::error_value("daemon worker timeout");
                        }
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                        break proto::error_value("daemon worker stopped");
                    }
                }
            };
            let mut buf = serde_json::to_string(&resp).unwrap_or_else(|_| "{}".into());
            buf.push('\n');
            if out.write_all(buf.as_bytes()).is_err() {
                break;
            }
            let _ = out.flush();
        }
    }

    pub fn run_loop(stop: Arc<AtomicBool>) -> Result<(), String> {
        let port = listen_port();
        let listener = TcpListener::bind(("127.0.0.1", port))
            .map_err(|e| format!("bind 127.0.0.1:{port} failed: {e}"))?;
        let _ = listener.set_nonblocking(true);

        // Single worker thread owns COM/WMI; connections are served concurrently
        // and funnel requests to it. Worker checks `stop` between jobs so a dead
        // client or long WMI call cannot block shutdown indefinitely.
        let (tx, rx) = std::sync::mpsc::channel::<Job>();
        let stop_worker = stop.clone();
        let worker = std::thread::spawn(move || {
            let mut rt = Runtime::new();
            loop {
                while let Ok(job) = rx.try_recv() {
                    let Job::Req { req, trusted_writer, reply } = job;
                    let resp = rt.handle(&req, trusted_writer);
                    let _ = reply.send(resp);
                }
                if stop_worker.load(Ordering::SeqCst) {
                    break;
                }
                rt.tick();
                std::thread::sleep(Duration::from_millis(10));
            }
        });

        let active = Arc::new(AtomicUsize::new(0));
        let mut handles = Vec::new();
        while !stop.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((stream, _addr)) => {
                    if active.load(Ordering::Relaxed) >= MAX_CONNECTIONS {
                        let mut s = stream;
                        let msg = b"{\"ok\":false,\"error\":\"too many connections\"}\n";
                        let _ = s.write_all(msg);
                        continue;
                    }
                    active.fetch_add(1, Ordering::Relaxed);
                    let tx2 = tx.clone();
                    let stop2 = stop.clone();
                    let active2 = active.clone();
                    handles.push(std::thread::spawn(move || {
                        serve_conn(stream, tx2, stop2);
                        active2.fetch_sub(1, Ordering::Relaxed);
                    }));
                    handles.retain(|h| !h.is_finished());
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(30));
                }
                Err(_) => std::thread::sleep(Duration::from_millis(100)),
            }
        }
        drop(tx);
        // Do NOT join connection threads: idle keep-alive sockets exit within
        // one 500 ms read-timeout tick on their own after `stop` is set.
        let _ = worker.join();
        Ok(())
    }
}

#[cfg(windows)]
mod windows_service_main {
    use std::ffi::OsString;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::time::Duration;

    use windows_service::service::{
        ServiceControl, ServiceControlAccept, ServiceExitCode, ServiceState, ServiceStatus,
        ServiceType,
    };
    use windows_service::service_control_handler::{self, ServiceControlHandlerResult};
    use windows_service::{define_windows_service, service_dispatcher};

    use crate::svc;

    define_windows_service!(ffi_service_main, service_main);

    fn service_main(_args: Vec<OsString>) {
        let stop = Arc::new(AtomicBool::new(false));
        let stop2 = stop.clone();
        let handler = move |control| match control {
            ServiceControl::Stop | ServiceControl::Shutdown => {
                stop2.store(true, Ordering::SeqCst);
                ServiceControlHandlerResult::NoError
            }
            ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
            _ => ServiceControlHandlerResult::NotImplemented,
        };
        let status_handle = match service_control_handler::register(svc::SERVICE_NAME, handler) {
            Ok(h) => h,
            Err(_) => return,
        };
        // Report START_PENDING during initialization so SCM does not time out
        // the service while WMI/COM warms up.
        let _ = status_handle.set_service_status(ServiceStatus {
            service_type: ServiceType::OWN_PROCESS,
            current_state: ServiceState::StartPending,
            controls_accepted: ServiceControlAccept::empty(),
            exit_code: ServiceExitCode::Win32(0),
            checkpoint: 1,
            wait_hint: Duration::from_secs(10),
            process_id: None,
        });
        let _ = status_handle.set_service_status(ServiceStatus {
            service_type: ServiceType::OWN_PROCESS,
            current_state: ServiceState::Running,
            controls_accepted: ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN,
            exit_code: ServiceExitCode::Win32(0),
            checkpoint: 0,
            wait_hint: Duration::default(),
            process_id: None,
        });
        let result = svc::run_loop(stop.clone());
        // Non-zero exit code + failure_actions_on_non_crash_failures ensures SCM
        // restarts us even on clean-process-exit failures (e.g. port bind conflict).
        let exit_code = if result.is_ok() {
            ServiceExitCode::Win32(0)
        } else {
            ServiceExitCode::ServiceSpecific(1)
        };
        if let Err(e) = &result {
            svc::log_error(&format!("service run_loop failed: {e}"));
        }
        let _ = status_handle.set_service_status(ServiceStatus {
            service_type: ServiceType::OWN_PROCESS,
            current_state: ServiceState::Stopped,
            controls_accepted: ServiceControlAccept::empty(),
            exit_code,
            checkpoint: 0,
            wait_hint: Duration::default(),
            process_id: None,
        });
    }

    pub fn run_service() -> windows_service::Result<()> {
        service_dispatcher::start(svc::SERVICE_NAME, ffi_service_main)
    }

    use windows_service::service_manager::{ServiceManager, ServiceManagerAccess};
    use windows_service::service::{
        ServiceAccess, ServiceAction, ServiceActionType, ServiceErrorControl,
        ServiceFailureActions, ServiceFailureResetPeriod, ServiceInfo, ServiceStartType,
    };

    fn configure_failure_recovery(s: &windows_service::service::Service) -> windows_service::Result<()> {
        s.update_failure_actions(ServiceFailureActions {
            reset_period: ServiceFailureResetPeriod::After(Duration::from_secs(86400)),
            reboot_msg: None,
            command: None,
            actions: Some(vec![
                ServiceAction { action_type: ServiceActionType::Restart, delay: Duration::from_secs(5) },
                ServiceAction { action_type: ServiceActionType::Restart, delay: Duration::from_secs(10) },
                ServiceAction { action_type: ServiceActionType::Restart, delay: Duration::from_secs(30) },
            ]),
        })?;
        s.set_failure_actions_on_non_crash_failures(true)
    }

    /// Install (or reinstall) the service and wait until it is Running.
    /// Safe to re-run: an existing definition is stopped and replaced so the
    /// binary path is always refreshed.
    pub fn install() -> anyhow::Result<()> {
        let mgr = ServiceManager::local_computer(
            None::<&str>,
            ServiceManagerAccess::CREATE_SERVICE | ServiceManagerAccess::CONNECT,
        )?;
        let exe = std::env::current_exe()?;

        if let Ok(old) = mgr.open_service(
            svc::SERVICE_NAME,
            ServiceAccess::STOP | ServiceAccess::DELETE | ServiceAccess::QUERY_STATUS,
        ) {
            let _ = old.stop();
            for _ in 0..50 {
                match old.query_status() {
                    Ok(st) if st.current_state == ServiceState::Stopped => break,
                    _ => std::thread::sleep(Duration::from_millis(100)),
                }
            }
            let _ = old.delete();
            drop(old);
            for _ in 0..50 {
                if mgr
                    .open_service(svc::SERVICE_NAME, ServiceAccess::QUERY_STATUS)
                    .is_err()
                {
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }

        let info = ServiceInfo {
            name: svc::SERVICE_NAME.into(),
            display_name: svc::DISPLAY_NAME.into(),
            service_type: ServiceType::OWN_PROCESS,
            start_type: ServiceStartType::AutoStart,
            error_control: ServiceErrorControl::Normal,
            executable_path: exe.clone(),
            launch_arguments: Vec::new(),
            dependencies: Vec::new(),
            account_name: None,
            account_password: None,
        };
        let s = mgr.create_service(
            &info,
            ServiceAccess::START | ServiceAccess::QUERY_STATUS | ServiceAccess::CHANGE_CONFIG,
        )?;
        configure_failure_recovery(&s)?;
        s.start(&[] as &[&str])?;
        for _ in 0..100 {
            if let Ok(st) = s.query_status() {
                if st.current_state == ServiceState::Running {
                    println!(
                        "installed {} -> {} (running)",
                        svc::SERVICE_NAME,
                        exe.display()
                    );
                    return Ok(());
                }
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        anyhow::bail!("service installed but did not reach the Running state");
    }

    pub fn uninstall() -> anyhow::Result<()> {
        let mgr = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)?;
        let s = mgr.open_service(
            svc::SERVICE_NAME,
            ServiceAccess::STOP | ServiceAccess::DELETE | ServiceAccess::QUERY_STATUS,
        )?;
        let _ = s.stop();
        for _ in 0..50 {
            match s.query_status() {
                Ok(st) if st.current_state == ServiceState::Stopped => break,
                _ => std::thread::sleep(Duration::from_millis(100)),
            }
        }
        s.delete()?;
        drop(s);
        for _ in 0..50 {
            if mgr
                .open_service(svc::SERVICE_NAME, ServiceAccess::QUERY_STATUS)
                .is_err()
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        println!("stopped and deleted {}", svc::SERVICE_NAME);
        Ok(())
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(|s| s.as_str()) {
        Some("install") => {
            if let Err(e) = windows_service_main::install() {
                eprintln!("install failed: {e:#}");
                std::process::exit(1);
            }
        }
        Some("uninstall") => {
            if let Err(e) = windows_service_main::uninstall() {
                eprintln!("uninstall failed: {e:#}");
                std::process::exit(1);
            }
        }
        Some("run") => {
            let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            println!(
                "mmd console mode on 127.0.0.1:{} (Ctrl+C to stop)",
                svc::listen_port()
            );
            if let Err(e) = svc::run_loop(stop) {
                eprintln!("mmd: {e}");
                std::process::exit(1);
            }
        }
        _ => {
            if let Err(e) = windows_service_main::run_service() {
                eprintln!("service dispatch failed: {e}");
                std::process::exit(1);
            }
        }
    }
}
