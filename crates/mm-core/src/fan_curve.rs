//! Fan mode presets and pure curve interpolation logic.

use serde::{Deserialize, Serialize};

pub const MIN_PWM_PERCENT: u8 = 10;
pub const MAX_PWM_PERCENT: u8 = 100;
pub const MIN_CURVE_TEMP_C: f32 = 30.0;
pub const MAX_CURVE_TEMP_C: f32 = 95.0;
pub const MIN_CURVE_POINTS: usize = 2;
pub const MAX_CURVE_POINTS: usize = 16;

/// Below this temperature a curve will never be allowed to command 10% PWM
/// without immediate review; presets keep a moderate floor.
pub const FAN_TICK_INTERVAL_SECS: u64 = 2;
pub const OVERHEAT_TEMP_C: f32 = 88.0;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FanCurvePoint {
    pub temp_c: f32,
    pub pwm: u8,
}

#[derive(Debug, Clone, PartialEq)]
pub enum FanControl {
    Auto,
    Fixed { pwm: u8 },
    Curve { points: Vec<FanCurvePoint> },
}

pub fn preset_curve(name: &str) -> Option<Vec<FanCurvePoint>> {
    let pts: &[(f32, u8)] = match name {
        "quiet" => &[(35.0, 20), (55.0, 30), (70.0, 45), (85.0, 70), (95.0, 90)],
        "balanced" => &[(35.0, 28), (50.0, 38), (65.0, 55), (78.0, 78), (90.0, 100)],
        "performance" => &[(35.0, 40), (50.0, 52), (65.0, 72), (80.0, 90), (90.0, 100)],
        _ => return None,
    };
    Some(
        pts.iter()
            .map(|&(temp_c, pwm)| FanCurvePoint { temp_c, pwm })
            .collect(),
    )
}

pub fn validate_points(points: &[FanCurvePoint]) -> Result<(), String> {
    if points.len() < MIN_CURVE_POINTS || points.len() > MAX_CURVE_POINTS {
        return Err(format!(
            "curve needs {MIN_CURVE_POINTS}..={MAX_CURVE_POINTS} points (got {})",
            points.len()
        ));
    }
    for (i, p) in points.iter().enumerate() {
        if !p.temp_c.is_finite()
            || p.temp_c < MIN_CURVE_TEMP_C
            || p.temp_c > MAX_CURVE_TEMP_C
        {
            return Err(format!(
                "point {i} temp_c out of range {MIN_CURVE_TEMP_C}..{MAX_CURVE_TEMP_C}: {}",
                p.temp_c
            ));
        }
        if p.pwm < MIN_PWM_PERCENT || p.pwm > MAX_PWM_PERCENT {
            return Err(format!(
                "point {i} pwm out of range {MIN_PWM_PERCENT}..{MAX_PWM_PERCENT}: {}",
                p.pwm
            ));
        }
        if i > 0 {
            let prev = &points[i - 1];
            if p.temp_c <= prev.temp_c {
                return Err(format!("point {i} temp_c must strictly increase"));
            }
            if p.pwm < prev.pwm {
                return Err(format!("point {i} pwm must be monotonic non-decreasing"));
            }
        }
    }
    Ok(())
}

pub fn validate_fixed_pwm(pwm: u8) -> Result<(), String> {
    if (MIN_PWM_PERCENT..=MAX_PWM_PERCENT).contains(&pwm) {
        Ok(())
    } else {
        Err(format!("pwm must be {MIN_PWM_PERCENT}..={MAX_PWM_PERCENT} (got {pwm})"))
    }
}

/// Piecewise-linear temperature (°C) -> PWM (%) with clamping at both ends.
pub fn curve_pwm_at(points: &[FanCurvePoint], temp_c: f32) -> u8 {
    if points.is_empty() || temp_c.is_nan() {
        return 100;
    }
    if temp_c <= points[0].temp_c {
        return points[0].pwm.clamp(MIN_PWM_PERCENT, MAX_PWM_PERCENT);
    }
    for pair in points.windows(2) {
        let a = &pair[0];
        let b = &pair[1];
        if temp_c <= b.temp_c {
            let span = b.temp_c - a.temp_c;
            if span <= f32::EPSILON {
                return b.pwm.clamp(MIN_PWM_PERCENT, MAX_PWM_PERCENT);
            }
            let t = ((temp_c - a.temp_c) / span).clamp(0.0, 1.0);
            let pwm = a.pwm as f32 + t * (b.pwm as f32 - a.pwm as f32);
            return (pwm.round() as u8).clamp(MIN_PWM_PERCENT, MAX_PWM_PERCENT);
        }
    }
    points[points.len() - 1].pwm.clamp(MIN_PWM_PERCENT, MAX_PWM_PERCENT)
}

/// Decide whether the curve engine must hand control back to EC immediately.
pub fn should_fallback_to_auto(temp_c: Option<f32>, temp_age_secs: f64) -> Option<&'static str> {
    match temp_c {
        None => Some("temperature read unavailable"),
        Some(t) if !t.is_finite() => Some("temperature reading invalid"),
        Some(t) if t >= OVERHEAT_TEMP_C => Some("temperature reached overheat threshold"),
        _ if temp_age_secs > 6.0 => Some("temperature sample stale"),
        _ => None,
    }
}

pub fn percent_to_raw(pwm: u8) -> u8 {
    ((pwm as u32 * 255 + 50) / 100).clamp(1, 255) as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interpolation_clamps_and_interpolates() {
        let pts = preset_curve("balanced").unwrap();
        validate_points(&pts).unwrap();
        assert_eq!(curve_pwm_at(&pts, 10.0), 28);
        assert_eq!(curve_pwm_at(&pts, 100.0), 100);
        assert_eq!(curve_pwm_at(&pts, 57.5), 47);
        assert_eq!(percent_to_raw(50), 128);
    }

    #[test]
    fn validation_rejects_bad_curves() {
        assert!(validate_points(&[]).is_err());
        assert!(validate_points(&[FanCurvePoint { temp_c: 50.0, pwm: 30 }]).is_err());
        assert!(validate_points(&[
            FanCurvePoint { temp_c: 50.0, pwm: 40 },
            FanCurvePoint { temp_c: 50.0, pwm: 50 },
        ])
        .is_err());
        assert!(validate_points(&[
            FanCurvePoint { temp_c: 40.0, pwm: 60 },
            FanCurvePoint { temp_c: 60.0, pwm: 50 },
        ])
        .is_err());
        assert!(validate_points(&[
            FanCurvePoint { temp_c: 40.0, pwm: 5 },
            FanCurvePoint { temp_c: 60.0, pwm: 50 },
        ])
        .is_err());
        assert!(validate_fixed_pwm(9).is_err());
        assert!(validate_fixed_pwm(101).is_err());
    }

    #[test]
    fn watchdog_falls_back_on_stale_or_hot() {
        assert!(should_fallback_to_auto(None, 0.0).is_some());
        assert!(should_fallback_to_auto(Some(90.0), 0.5).is_some());
        assert!(should_fallback_to_auto(Some(60.0), 7.0).is_some());
        assert!(should_fallback_to_auto(Some(60.0), 1.0).is_none());
    }
}
