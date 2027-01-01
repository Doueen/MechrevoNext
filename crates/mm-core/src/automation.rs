//! Automation rules: power-source scenes, time schedules and process triggers.

use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};

/// A power-source transition must stay consistent for this long before the
/// scene is applied (avoids flapping around loose DC jacks / power glitches).
pub const SCENE_DEBOUNCE_SECS: u64 = 4;

/// Fan modes a scene may request (safe presets only — no fixed PWM).
pub const SCENE_FAN_MODES: [&str; 4] = ["auto", "quiet", "balanced", "performance"];

/// Bit 0 = Monday ... bit 6 = Sunday.
pub const ALL_DAYS: u8 = 0b0111_1111;
pub const MAX_SCHEDULE_RULES: usize = 16;
pub const MAX_PROCESS_RULES: usize = 16;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct SceneAction {
    /// 1 = standard, 2 = performance; `None` = leave the firmware mode alone.
    pub perf_mode: Option<u8>,
    /// One of `SCENE_FAN_MODES`; `None` = leave the fan mode alone.
    pub fan_mode: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScheduleRule {
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Bit 0 = Monday ... bit 6 = Sunday.
    pub days: u8,
    /// Local time "HH:MM" (inclusive start).
    pub start: String,
    /// Local time "HH:MM" (exclusive end). `end <= start` means the window
    /// crosses midnight and ends on the following day.
    pub end: String,
    pub action: SceneAction,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProcessRule {
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Executable name, e.g. `game.exe` (case-insensitive, `.exe` optional).
    pub process: String,
    pub action: SceneAction,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SceneConfig {
    pub enabled: bool,
    pub ac: SceneAction,
    pub battery: SceneAction,
    #[serde(default)]
    pub schedules: Vec<ScheduleRule>,
    #[serde(default)]
    pub processes: Vec<ProcessRule>,
}

impl Default for SceneConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            ac: SceneAction {
                perf_mode: Some(2),
                fan_mode: Some("performance".into()),
            },
            battery: SceneAction {
                perf_mode: Some(1),
                fan_mode: Some("quiet".into()),
            },
            schedules: Vec::new(),
            processes: Vec::new(),
        }
    }
}

impl SceneConfig {
    pub fn action_for(&self, ac: bool) -> &SceneAction {
        if ac {
            &self.ac
        } else {
            &self.battery
        }
    }
}

fn validate_action(label: &str, action: &SceneAction) -> Result<(), String> {
    if let Some(mode) = action.perf_mode {
        if mode != 1 && mode != 2 {
            return Err(format!("{label}.perf_mode must be 1 or 2 (got {mode})"));
        }
    }
    if let Some(fan) = action.fan_mode.as_deref() {
        if !SCENE_FAN_MODES.contains(&fan) {
            return Err(format!(
                "{label}.fan_mode must be one of {:?} (got {fan})",
                SCENE_FAN_MODES
            ));
        }
    }
    Ok(())
}

/// Parse a local "HH:MM" clock string into minutes since midnight.
pub fn parse_hhmm(s: &str) -> Option<u16> {
    let (h, m) = s.trim().split_once(':')?;
    if h.is_empty() || h.len() > 2 || m.len() != 2 {
        return None;
    }
    if !h.bytes().all(|b| b.is_ascii_digit()) || !m.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let h: u16 = h.parse().ok()?;
    let m: u16 = m.parse().ok()?;
    if h > 23 || m > 59 {
        return None;
    }
    Some(h * 60 + m)
}

fn valid_process_name(name: &str) -> bool {
    let t = name.trim();
    !t.is_empty()
        && t.len() <= 128
        && t != "."
        && t != ".."
        && !t.contains(['\\', '/', ':', '*', '?', '"', '<', '>', '|'])
        && !t.chars().any(|c| c.is_control())
}

fn normalize_exe(name: &str) -> String {
    let lower = name.trim().to_ascii_lowercase();
    lower
        .strip_suffix(".exe")
        .map(str::to_string)
        .unwrap_or(lower)
}

/// Is this schedule rule's time window active at the given local weekday
/// (0 = Monday) and minute of day?
pub fn schedule_active(rule: &ScheduleRule, weekday_mon0: u8, minute: u16) -> bool {
    let (Some(start), Some(end)) = (parse_hhmm(&rule.start), parse_hhmm(&rule.end)) else {
        return false;
    };
    let day = weekday_mon0 % 7;
    let today = 1u8 << day;
    let yesterday = 1u8 << ((day + 6) % 7);
    if start < end {
        (rule.days & today) != 0 && minute >= start && minute < end
    } else {
        // Overnight window: e.g. 22:00–07:00 started yesterday also counts.
        ((rule.days & today) != 0 && minute >= start)
            || ((rule.days & yesterday) != 0 && minute < end)
    }
}

/// Does any running executable match this rule's process name?
pub fn process_matches(rule_process: &str, running: &[String]) -> bool {
    let want = normalize_exe(rule_process);
    !want.is_empty() && running.iter().any(|p| normalize_exe(p) == want)
}

#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedAction {
    /// Stable identity of (source, action) used to avoid re-applying every tick.
    pub key: String,
    pub label: String,
    pub action: SceneAction,
}

fn action_signature(action: &SceneAction) -> String {
    format!(
        "{}|{}",
        action
            .perf_mode
            .map(|m| m.to_string())
            .unwrap_or_else(|| "-".into()),
        action.fan_mode.as_deref().unwrap_or("-")
    )
}

/// Pick the action for the current moment. Priority:
/// process rule (first match) > schedule rule (first active) > power scene.
pub fn resolve_automation(
    cfg: &SceneConfig,
    weekday_mon0: u8,
    minute: u16,
    stable_ac: Option<bool>,
    running: &[String],
) -> Option<ResolvedAction> {
    if !cfg.enabled {
        return None;
    }
    for (i, rule) in cfg.processes.iter().enumerate() {
        if rule.enabled && process_matches(&rule.process, running) {
            return Some(ResolvedAction {
                key: format!("process:{i}:{}", action_signature(&rule.action)),
                label: format!("进程 {}", rule.process.trim()),
                action: rule.action.clone(),
            });
        }
    }
    for (i, rule) in cfg.schedules.iter().enumerate() {
        if rule.enabled && schedule_active(rule, weekday_mon0, minute) {
            return Some(ResolvedAction {
                key: format!("schedule:{i}:{}", action_signature(&rule.action)),
                label: format!("计划 {}–{}", rule.start.trim(), rule.end.trim()),
                action: rule.action.clone(),
            });
        }
    }
    stable_ac.map(|ac| ResolvedAction {
        key: format!(
            "power:{}:{}",
            if ac { "ac" } else { "battery" },
            action_signature(cfg.action_for(ac))
        ),
        label: if ac { "交流电源" } else { "电池供电" }.into(),
        action: cfg.action_for(ac).clone(),
    })
}

pub fn validate_scene_config(cfg: &SceneConfig) -> Result<(), String> {
    validate_action("ac", &cfg.ac)?;
    validate_action("battery", &cfg.battery)?;
    if cfg.schedules.len() > MAX_SCHEDULE_RULES {
        return Err(format!(
            "too many schedule rules (max {MAX_SCHEDULE_RULES})"
        ));
    }
    for (i, rule) in cfg.schedules.iter().enumerate() {
        let label = format!("schedules[{i}]");
        if rule.days == 0 || rule.days & !ALL_DAYS != 0 {
            return Err(format!("{label}.days must be a non-empty Mon–Sun mask"));
        }
        let (Some(start), Some(end)) = (parse_hhmm(&rule.start), parse_hhmm(&rule.end)) else {
            return Err(format!("{label} start/end must be HH:MM"));
        };
        if start == end {
            return Err(format!("{label} start and end must differ"));
        }
        validate_action(&label, &rule.action)?;
    }
    if cfg.processes.len() > MAX_PROCESS_RULES {
        return Err(format!(
            "too many process rules (max {MAX_PROCESS_RULES})"
        ));
    }
    for (i, rule) in cfg.processes.iter().enumerate() {
        let label = format!("processes[{i}]");
        if !valid_process_name(&rule.process) {
            return Err(format!(
                "{label}.process must be a plain executable name (e.g. game.exe)"
            ));
        }
        validate_action(&label, &rule.action)?;
    }
    Ok(())
}

/// Debounce helper: returns `Some(ac)` once the observed power source has been
/// stable for `SCENE_DEBOUNCE_SECS`.
#[derive(Debug, Default)]
pub struct PowerDebounce {
    candidate: Option<bool>,
    since: Option<Instant>,
}

impl PowerDebounce {
    pub fn observe(&mut self, ac: bool, now: Instant) -> Option<bool> {
        match (self.candidate, self.since) {
            (Some(c), Some(t)) if c == ac => {
                if now.saturating_duration_since(t) >= Duration::from_secs(SCENE_DEBOUNCE_SECS) {
                    Some(ac)
                } else {
                    None
                }
            }
            _ => {
                self.candidate = Some(ac);
                self.since = Some(now);
                None
            }
        }
    }

    pub fn reset(&mut self) {
        self.candidate = None;
        self.since = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_is_valid_and_disabled() {
        let cfg = SceneConfig::default();
        assert!(!cfg.enabled);
        assert!(validate_scene_config(&cfg).is_ok());
        assert_eq!(cfg.action_for(true).perf_mode, Some(2));
        assert_eq!(cfg.action_for(false).fan_mode.as_deref(), Some("quiet"));
    }

    #[test]
    fn validation_rejects_unknown_modes() {
        let mut cfg = SceneConfig {
            enabled: true,
            ac: SceneAction {
                perf_mode: Some(3),
                fan_mode: None,
            },
            battery: SceneAction::default(),
            schedules: Vec::new(),
            processes: Vec::new(),
        };
        assert!(validate_scene_config(&cfg).is_err());
        cfg.ac.perf_mode = Some(1);
        cfg.ac.fan_mode = Some("manual".into());
        assert!(validate_scene_config(&cfg).is_err());
        cfg.ac.fan_mode = Some("quiet".into());
        cfg.battery.perf_mode = Some(0);
        assert!(validate_scene_config(&cfg).is_err());
        assert!(validate_scene_config(&SceneConfig {
            enabled: true,
            ac: SceneAction::default(),
            battery: SceneAction::default(),
            schedules: Vec::new(),
            processes: Vec::new(),
        })
        .is_ok());
    }

    fn perf_only() -> SceneAction {
        SceneAction {
            perf_mode: Some(2),
            fan_mode: Some("performance".into()),
        }
    }

    #[test]
    fn hhmm_parsing() {
        assert_eq!(parse_hhmm("00:00"), Some(0));
        assert_eq!(parse_hhmm("22:30"), Some(1350));
        assert_eq!(parse_hhmm("7:05"), Some(425));
        for bad in ["", "24:00", "12:60", "12", "aa:bb", "1:2:3", "123:00"] {
            assert!(parse_hhmm(bad).is_none(), "should reject {bad:?}");
        }
    }

    #[test]
    fn schedule_windows_day_and_overnight() {
        let rule = ScheduleRule {
            enabled: true,
            days: 0b0000_1111, // Mon–Thu
            start: "22:00".into(),
            end: "07:00".into(),
            action: perf_only(),
        };
        // Monday 22:30 → active; Tuesday 06:00 (started Monday) → active.
        assert!(schedule_active(&rule, 0, 22 * 60 + 30));
        assert!(schedule_active(&rule, 1, 6 * 60));
        // Tuesday 07:00 → end is exclusive.
        assert!(!schedule_active(&rule, 1, 7 * 60));
        // Friday 06:00 belongs to Thursday night → active; Saturday 06:00 is
        // Friday night → inactive (Friday not in mask).
        assert!(schedule_active(&rule, 4, 6 * 60));
        assert!(!schedule_active(&rule, 5, 6 * 60));
        // Daytime window with weekday mask.
        let day = ScheduleRule {
            enabled: true,
            days: 0b001_1111, // Mon–Fri
            start: "09:00".into(),
            end: "18:00".into(),
            action: perf_only(),
        };
        assert!(schedule_active(&day, 2, 9 * 60));
        assert!(!schedule_active(&day, 2, 18 * 60));
        assert!(!schedule_active(&day, 5, 10 * 60));
    }

    #[test]
    fn process_matching_is_case_insensitive_and_exe_optional() {
        let running = vec!["Game.EXE".to_string(), "explorer.exe".to_string()];
        assert!(process_matches("game", &running));
        assert!(process_matches("GAME.exe", &running));
        assert!(!process_matches("game2.exe", &running));
        assert!(!process_matches("", &running));
    }

    #[test]
    fn resolution_priority_process_then_schedule_then_power() {
        let mut cfg = SceneConfig::default();
        cfg.enabled = true;
        cfg.schedules.push(ScheduleRule {
            enabled: true,
            days: ALL_DAYS,
            start: "00:00".into(),
            end: "23:59".into(),
            action: SceneAction {
                perf_mode: Some(1),
                fan_mode: Some("quiet".into()),
            },
        });
        cfg.processes.push(ProcessRule {
            enabled: true,
            process: "game.exe".into(),
            action: perf_only(),
        });
        let noon = 12 * 60;
        // Process wins over schedule.
        let r = resolve_automation(&cfg, 2, noon, Some(true), &["game.exe".into()]).unwrap();
        assert!(r.key.starts_with("process:0"));
        assert_eq!(r.action.perf_mode, Some(2));
        // Without the process the schedule wins over power.
        let r = resolve_automation(&cfg, 2, noon, Some(true), &[]).unwrap();
        assert!(r.key.starts_with("schedule:0"));
        assert_eq!(r.action.perf_mode, Some(1));
        // Disabled master switch resolves nothing.
        cfg.enabled = false;
        assert!(resolve_automation(&cfg, 2, noon, Some(true), &["game.exe".into()]).is_none());
    }

    #[test]
    fn rule_validation() {
        let mut cfg = SceneConfig::default();
        cfg.schedules.push(ScheduleRule {
            enabled: true,
            days: 0,
            start: "22:00".into(),
            end: "07:00".into(),
            action: perf_only(),
        });
        assert!(validate_scene_config(&cfg).is_err());
        cfg.schedules[0].days = ALL_DAYS;
        assert!(validate_scene_config(&cfg).is_ok());
        cfg.schedules[0].start = "22:00".into();
        cfg.schedules[0].end = "22:00".into();
        assert!(validate_scene_config(&cfg).is_err());
        cfg.schedules[0].end = "25:00".into();
        assert!(validate_scene_config(&cfg).is_err());

        cfg.schedules.clear();
        cfg.processes.push(ProcessRule {
            enabled: true,
            process: "C:\\game.exe".into(),
            action: perf_only(),
        });
        assert!(validate_scene_config(&cfg).is_err());
        cfg.processes[0].process = "game.exe".into();
        assert!(validate_scene_config(&cfg).is_ok());
    }

    #[test]
    fn debounce_requires_stable_window_and_resets_on_flap() {
        let t0 = Instant::now();
        let mut d = PowerDebounce::default();
        assert_eq!(d.observe(true, t0), None);
        assert_eq!(d.observe(true, t0 + Duration::from_secs(2)), None);
        // Glitch to battery resets the AC timer.
        assert_eq!(d.observe(false, t0 + Duration::from_secs(3)), None);
        assert_eq!(d.observe(true, t0 + Duration::from_secs(4)), None);
        assert_eq!(d.observe(true, t0 + Duration::from_secs(7)), None);
        assert_eq!(d.observe(true, t0 + Duration::from_secs(8)), Some(true));
        // Staying on AC keeps reporting the stable source (caller dedups).
        assert_eq!(d.observe(true, t0 + Duration::from_secs(10)), Some(true));
        d.reset();
        assert_eq!(d.observe(true, t0 + Duration::from_secs(11)), None);
    }
}
