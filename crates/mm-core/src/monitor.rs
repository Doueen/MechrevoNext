//! Telemetry history ring buffer, battery charge statistics and alert rules.
//!
//! Everything here is pure state/logic (no Windows APIs) so the daemon worker
//! can feed it from its 1 Hz tick and unit tests can drive it directly.

use serde::{Deserialize, Serialize};
use std::collections::VecDeque;

/// Sampling cadence of the history ring buffer.
pub const HISTORY_INTERVAL_SECS: u64 = 2;
/// 300 samples * 2 s = 10 minutes of history.
pub const HISTORY_MAX_SAMPLES: usize = 300;
pub const ALERT_EVENT_CAP: usize = 50;

pub const OVERHEAT_ALERT_C: f32 = 88.0;
pub const FAN_STALL_RPM: u16 = 300;
pub const CHARGE_LIMIT_INEFFECTIVE_W: f32 = 2.0;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct HistorySample {
    /// Unix seconds (UTC).
    pub t: u64,
    pub temp_c: Option<f32>,
    pub fan1: Option<u16>,
    pub fan2: Option<u16>,
    pub cpu_pct: Option<f32>,
    pub power_w: Option<f32>,
}

#[derive(Debug)]
pub struct HistoryBuffer {
    samples: VecDeque<HistorySample>,
    cap: usize,
}

impl HistoryBuffer {
    pub fn new(cap: usize) -> Self {
        let cap = cap.max(1);
        Self {
            samples: VecDeque::with_capacity(cap),
            cap,
        }
    }

    pub fn push(&mut self, sample: HistorySample) {
        if self.samples.len() >= self.cap {
            self.samples.pop_front();
        }
        self.samples.push_back(sample);
    }

    pub fn samples(&self) -> Vec<HistorySample> {
        self.samples.iter().cloned().collect()
    }

    pub fn len(&self) -> usize {
        self.samples.len()
    }

    pub fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }
}

/// Persistent cumulative charge/discharge energy counters (Wh).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ChargeStats {
    /// Local calendar day (`YYYY-MM-DD`) the `today_*` counters belong to.
    pub date: String,
    pub today_charged_wh: f64,
    pub today_discharged_wh: f64,
    pub total_charged_wh: f64,
    pub total_discharged_wh: f64,
}

impl ChargeStats {
    pub fn new(date: &str) -> Self {
        Self {
            date: date.to_string(),
            today_charged_wh: 0.0,
            today_discharged_wh: 0.0,
            total_charged_wh: 0.0,
            total_discharged_wh: 0.0,
        }
    }

    /// Integrate one power sample over `dt_secs`.
    ///
    /// `power_w` is positive while charging and negative while discharging
    /// (same convention as `BatterySensor::sample`). Returns `true` when the
    /// calendar day rolled over and the `today_*` counters were reset.
    pub fn observe(
        &mut self,
        date: &str,
        power_w: f32,
        charging: bool,
        discharging: bool,
        dt_secs: f64,
    ) -> bool {
        let mut rolled = false;
        if self.date != date {
            self.date = date.to_string();
            self.today_charged_wh = 0.0;
            self.today_discharged_wh = 0.0;
            rolled = true;
        }
        if !(power_w.is_finite() && dt_secs.is_finite()) || !(0.0..=30.0).contains(&dt_secs) {
            return rolled;
        }
        let wh = power_w.abs() as f64 * dt_secs / 3600.0;
        if charging && !discharging && power_w > 0.0 {
            self.today_charged_wh += wh;
            self.total_charged_wh += wh;
        } else if discharging && power_w < 0.0 {
            self.today_discharged_wh += wh;
            self.total_discharged_wh += wh;
        }
        rolled
    }

    pub fn rounded(&self) -> Self {
        let r4 = |v: f64| (v * 10_000.0).round() / 10_000.0;
        Self {
            date: self.date.clone(),
            today_charged_wh: r4(self.today_charged_wh),
            today_discharged_wh: r4(self.today_discharged_wh),
            total_charged_wh: r4(self.total_charged_wh),
            total_discharged_wh: r4(self.total_discharged_wh),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ActiveAlert {
    pub id: String,
    pub level: String,
    pub text: String,
    pub since: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AlertEvent {
    pub t: u64,
    pub kind: String,
    pub id: String,
    pub level: String,
    pub text: String,
}

#[derive(Debug, Clone, Default)]
pub struct AlertInput {
    pub temp_c: Option<f32>,
    pub fan_mode: String,
    pub fan1: Option<u16>,
    pub fan2: Option<u16>,
    pub fan_fallback: Option<String>,
    pub battery_limit_enabled: bool,
    pub battery_limit_lower: u8,
    pub battery_pct: u8,
    pub charging: bool,
    pub power_w: Option<f32>,
}

/// Evaluate the alert rules against the latest sample.
pub fn evaluate_rules(input: &AlertInput) -> Vec<ActiveAlert> {
    let mut out = Vec::new();

    if let Some(t) = input.temp_c {
        if t >= OVERHEAT_ALERT_C {
            out.push(ActiveAlert {
                id: "overheat".into(),
                level: "crit".into(),
                text: format!("核心温度过高：{t:.1}°C（阈值 {OVERHEAT_ALERT_C:.0}°C）"),
                since: 0,
            });
        }
    }

    if let Some(reason) = input.fan_fallback.as_deref() {
        if !reason.is_empty() {
            out.push(ActiveAlert {
                id: "fan_fallback".into(),
                level: "warn".into(),
                text: format!("风扇控制已交还固件：{reason}"),
                since: 0,
            });
        }
    }

    // EC auto fan control may legitimately stop the fans at idle, so a stall
    // is only suspicious while a software fan mode is supposed to drive PWM.
    if input.fan_mode != "auto" {
        for (idx, rpm) in [input.fan1, input.fan2].into_iter().enumerate() {
            if let Some(r) = rpm {
                if r < FAN_STALL_RPM {
                    out.push(ActiveAlert {
                        id: format!("fan_stall_{}", idx + 1),
                        level: "crit".into(),
                        text: format!(
                            "风扇{}转速过低：{} RPM（风扇模式 {}）",
                            idx + 1,
                            r,
                            input.fan_mode
                        ),
                        since: 0,
                    });
                }
            }
        }
    }

    // PMC2 write echoes only prove the mailbox accepted the command. The real
    // proof that the limit works is that charging current actually stops once
    // the battery is at/above the stop threshold.
    if input.battery_limit_enabled && input.charging {
        if let Some(pw) = input.power_w {
            if pw > CHARGE_LIMIT_INEFFECTIVE_W && input.battery_pct >= input.battery_limit_lower {
                out.push(ActiveAlert {
                    id: "charge_limit".into(),
                    level: "warn".into(),
                    text: format!(
                        "限充可能未生效：电量 {}%（停止阈值 {}%）仍以 +{pw:.1} W 充电",
                        input.battery_pct, input.battery_limit_lower
                    ),
                    since: 0,
                });
            }
        }
    }

    out
}

#[derive(Debug)]
pub struct AlertTracker {
    pub active: Vec<ActiveAlert>,
    events: VecDeque<AlertEvent>,
    pub max_events: usize,
}

impl Default for AlertTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl AlertTracker {
    pub fn new() -> Self {
        Self {
            active: Vec::new(),
            events: VecDeque::with_capacity(ALERT_EVENT_CAP),
            max_events: ALERT_EVENT_CAP,
        }
    }

    /// Seed the event log with previously persisted events (oldest first).
    pub fn load_events(&mut self, events: Vec<AlertEvent>) {
        self.events.clear();
        for ev in events {
            self.push_event(ev);
        }
    }

    pub fn events(&self) -> Vec<AlertEvent> {
        self.events.iter().cloned().collect()
    }

    fn push_event(&mut self, ev: AlertEvent) {
        if self.events.len() >= self.max_events {
            self.events.pop_front();
        }
        self.events.push_back(ev);
    }

    /// Re-evaluate all rules. Returns only the events created by this call
    /// (`raise` for newly active alerts, `clear` for resolved ones).
    pub fn evaluate(&mut self, input: &AlertInput, now: u64) -> Vec<AlertEvent> {
        let desired = evaluate_rules(input);
        let mut new_events = Vec::new();

        let desired_ids: Vec<String> = desired.iter().map(|d| d.id.clone()).collect();
        let mut cleared = Vec::new();
        self.active.retain(|a| {
            if desired_ids.iter().any(|id| id == &a.id) {
                true
            } else {
                cleared.push(a.clone());
                false
            }
        });
        for a in cleared {
            let ev = AlertEvent {
                t: now,
                kind: "clear".into(),
                id: a.id,
                level: a.level,
                text: a.text,
            };
            self.push_event(ev.clone());
            new_events.push(ev);
        }

        let mut next = Vec::with_capacity(desired.len());
        for mut d in desired {
            if let Some(existing) = self.active.iter().find(|a| a.id == d.id) {
                d.since = existing.since;
            } else {
                d.since = now;
                let ev = AlertEvent {
                    t: now,
                    kind: "raise".into(),
                    id: d.id.clone(),
                    level: d.level.clone(),
                    text: d.text.clone(),
                };
                self.push_event(ev.clone());
                new_events.push(ev);
            }
            next.push(d);
        }
        self.active = next;
        new_events
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(t: u64) -> HistorySample {
        HistorySample {
            t,
            temp_c: Some(50.0),
            fan1: Some(3000),
            fan2: Some(3100),
            cpu_pct: Some(10.0),
            power_w: Some(5.0),
        }
    }

    #[test]
    fn history_buffer_keeps_newest_and_caps_length() {
        let mut h = HistoryBuffer::new(3);
        for t in 1..=5 {
            h.push(sample(t));
        }
        let s = h.samples();
        assert_eq!(s.len(), 3);
        assert_eq!(s.iter().map(|x| x.t).collect::<Vec<_>>(), vec![3, 4, 5]);
    }

    #[test]
    fn charge_stats_accumulate_and_reset_daily() {
        let mut st = ChargeStats::new("2026-12-30");
        // 36 W charging for 10 s = 0.1 Wh
        assert!(!st.observe("2026-12-30", 36.0, true, false, 10.0));
        assert!((st.today_charged_wh - 0.1).abs() < 1e-9);
        assert!((st.total_charged_wh - 0.1).abs() < 1e-9);
        // 18 W discharging for 20 s = 0.1 Wh
        assert!(!st.observe("2026-12-30", -18.0, false, true, 20.0));
        assert!((st.today_discharged_wh - 0.1).abs() < 1e-9);
        // Held / idle samples contribute nothing.
        st.observe("2026-12-30", 0.0, false, false, 5.0);
        assert!((st.total_charged_wh - 0.1).abs() < 1e-9);
        assert!((st.total_discharged_wh - 0.1).abs() < 1e-9);
        // Day rollover resets today's counters but keeps totals.
        assert!(st.observe("2026-12-31", 36.0, true, false, 10.0));
        assert_eq!(st.date, "2026-12-31");
        assert!((st.today_charged_wh - 0.1).abs() < 1e-9);
        assert_eq!(st.today_discharged_wh, 0.0);
        assert!((st.total_charged_wh - 0.2).abs() < 1e-9);
    }

    #[test]
    fn charge_stats_ignore_bogus_dt() {
        let mut st = ChargeStats::new("2026-12-30");
        st.observe("2026-12-30", 36.0, true, false, 0.0);
        st.observe("2026-12-30", 36.0, true, false, 999.0);
        st.observe("2026-12-30", f32::NAN, true, false, 1.0);
        assert_eq!(st.total_charged_wh, 0.0);
    }

    #[test]
    fn alert_rules_cover_overheat_stall_fallback_and_limit() {
        let base = AlertInput {
            fan_mode: "auto".into(),
            ..Default::default()
        };
        assert!(evaluate_rules(&base).is_empty());

        let hot = AlertInput {
            temp_c: Some(88.0),
            ..base.clone()
        };
        assert_eq!(evaluate_rules(&hot)[0].id, "overheat");

        // Auto mode may stop fans at idle -> no stall alert.
        let auto_idle = AlertInput {
            fan1: Some(0),
            fan2: Some(0),
            ..base.clone()
        };
        assert!(evaluate_rules(&auto_idle).is_empty());

        let stalled = AlertInput {
            fan_mode: "quiet".into(),
            fan1: Some(100),
            fan2: Some(2500),
            ..base.clone()
        };
        let ids: Vec<_> = evaluate_rules(&stalled).into_iter().map(|a| a.id).collect();
        assert_eq!(ids, vec!["fan_stall_1"]);

        let fallback = AlertInput {
            fan_fallback: Some("temperature read unavailable".into()),
            ..base.clone()
        };
        assert_eq!(evaluate_rules(&fallback)[0].id, "fan_fallback");

        let charging_at_limit = AlertInput {
            battery_limit_enabled: true,
            battery_limit_lower: 80,
            battery_pct: 80,
            charging: true,
            power_w: Some(9.5),
            ..base.clone()
        };
        assert_eq!(evaluate_rules(&charging_at_limit)[0].id, "charge_limit");

        let below_limit = AlertInput {
            battery_pct: 60,
            ..charging_at_limit.clone()
        };
        assert!(evaluate_rules(&below_limit).is_empty());

        let not_charging = AlertInput {
            charging: false,
            power_w: Some(0.0),
            ..charging_at_limit
        };
        assert!(evaluate_rules(&not_charging).is_empty());
    }

    #[test]
    fn tracker_emits_raise_once_and_clear_once() {
        let mut tr = AlertTracker::new();
        let hot = AlertInput {
            temp_c: Some(90.0),
            ..Default::default()
        };
        let ev = tr.evaluate(&hot, 100);
        assert_eq!(ev.len(), 1);
        assert_eq!(ev[0].kind, "raise");
        assert_eq!(tr.active[0].since, 100);
        assert_eq!(tr.active[0].text, "核心温度过高：90.0°C（阈值 88°C）");

        // Same condition again: active text refreshes, no new event.
        let hotter = AlertInput {
            temp_c: Some(91.0),
            ..Default::default()
        };
        assert!(tr.evaluate(&hotter, 102).is_empty());
        assert_eq!(tr.active[0].since, 100);
        assert_eq!(tr.active[0].text, "核心温度过高：91.0°C（阈值 88°C）");

        let cool = AlertInput {
            temp_c: Some(70.0),
            ..Default::default()
        };
        let ev = tr.evaluate(&cool, 110);
        assert_eq!(ev.len(), 1);
        assert_eq!(ev[0].kind, "clear");
        assert!(tr.active.is_empty());
        assert_eq!(tr.events().len(), 2);
    }

    #[test]
    fn tracker_caps_event_log() {
        let mut tr = AlertTracker::new();
        for k in 0..(ALERT_EVENT_CAP as u64 * 2) {
            let hot = k % 2 == 0;
            tr.evaluate(
                &AlertInput {
                    temp_c: if hot { Some(95.0) } else { Some(50.0) },
                    ..Default::default()
                },
                k,
            );
        }
        assert_eq!(tr.events().len(), ALERT_EVENT_CAP);
        assert_eq!(tr.events().last().unwrap().t, ALERT_EVENT_CAP as u64 * 2 - 1);
    }
}
