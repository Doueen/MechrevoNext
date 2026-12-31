//! Power-source scene automation: AC vs battery actions plus debounce logic.

use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};

/// A power-source transition must stay consistent for this long before the
/// scene is applied (avoids flapping around loose DC jacks / power glitches).
pub const SCENE_DEBOUNCE_SECS: u64 = 4;

/// Fan modes a scene may request (safe presets only — no fixed PWM).
pub const SCENE_FAN_MODES: [&str; 4] = ["auto", "quiet", "balanced", "performance"];

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct SceneAction {
    /// 1 = standard, 2 = performance; `None` = leave the firmware mode alone.
    pub perf_mode: Option<u8>,
    /// One of `SCENE_FAN_MODES`; `None` = leave the fan mode alone.
    pub fan_mode: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SceneConfig {
    pub enabled: bool,
    pub ac: SceneAction,
    pub battery: SceneAction,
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

pub fn validate_scene_config(cfg: &SceneConfig) -> Result<(), String> {
    for (label, action) in [("ac", &cfg.ac), ("battery", &cfg.battery)] {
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
        })
        .is_ok());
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
