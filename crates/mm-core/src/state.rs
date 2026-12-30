//! Combined system state snapshot shared by the service and the CLI.

use serde::Serialize;

use crate::sensors;
use crate::thermal;
use crate::wmi::OemWmi;

#[derive(Debug, Clone, Serialize, Default)]
pub struct DisplayState {
    pub w: u32,
    pub h: u32,
    pub hz: u32,
    pub bpp: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct SystemState {
    pub wmi_ver: Option<u32>,
    pub fans: Vec<Option<u16>>,
    pub perf_mode: Option<u8>,
    pub win_lock: Option<u8>,
    pub fn_lock: Option<u8>,
    pub copilot_lock: Option<u8>,
    pub turbo: Option<u8>,
    pub kbst: Option<u16>,
    pub mem_total_mb: u64,
    pub mem_used_mb: u64,
    pub mem_load: u32,
    pub ac_online: bool,
    pub battery_pct: u8,
    pub charging: bool,
    pub display: DisplayState,
    pub cpu_pct: f32,
    pub thermal_c: Option<f32>,
    pub battery_power_w: Option<f32>,
    pub battery_voltage_v: Option<f32>,
    pub battery_power_state: Option<String>,
}

impl SystemState {
    pub fn collect(
        w: Option<&OemWmi>,
        thermal: Option<&thermal::ThermalSensor>,
        cpu: &mut sensors::CpuSampler,
    ) -> Self {
        let mut s = SystemState {
            wmi_ver: None,
            fans: Vec::new(),
            perf_mode: None,
            win_lock: None,
            fn_lock: None,
            copilot_lock: None,
            turbo: None,
            kbst: None,
            mem_total_mb: 0,
            mem_used_mb: 0,
            mem_load: 0,
            ac_online: false,
            battery_pct: 0,
            charging: false,
            display: DisplayState::default(),
            cpu_pct: 0.0,
            thermal_c: None,
            battery_power_w: None,
            battery_voltage_v: None,
            battery_power_state: None,
        };
        if let Some(w) = w {
            s.wmi_ver = w.interface_version().ok();
            s.fans = (0u8..2).map(|i| w.fan_rpm(i).ok()).collect();
            s.perf_mode = w.perf_mode_code().ok();
            s.win_lock = w.win_lock().ok();
            s.fn_lock = w.fn_lock().ok();
            s.copilot_lock = w.copilot_lock().ok();
            s.turbo = w.turbo_state().ok();
            s.kbst = w.kbst().ok();
        }
        if let Some(m) = sensors::memory() {
            s.mem_total_mb = m.total_mb;
            s.mem_used_mb = m.used_mb;
            s.mem_load = m.load_percent;
        }
        if let Some(p) = sensors::power() {
            s.ac_online = p.ac_online;
            s.battery_pct = p.battery_percent;
            s.charging = p.charging;
        }
        if let Some(d) = sensors::display() {
            s.display = DisplayState {
                w: d.width,
                h: d.height,
                hz: d.refresh_hz,
                bpp: d.bpp,
            };
        }
        if let Some(c) = cpu.sample() {
            s.cpu_pct = c;
        }
        let temp = match thermal {
            Some(ts) => ts.hottest_celsius().ok().flatten(),
            None => None,
        };
        if let Some(t) = temp {
            s.thermal_c = Some((t * 10.0).round() / 10.0);
        }
        s
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn fans_array_keeps_slot_alignment_when_one_fan_missing() {
        // Simulate the alignment contract produced by collect(): a None in
        // slot 0 must serialize as null at index 0 rather than shifting fan 2.
        let fans = vec![None, Some(4000u16)];
        let v = serde_json::json!({ "fans": fans });
        assert_eq!(v["fans"][0], serde_json::Value::Null);
        assert_eq!(v["fans"][1], 4000);
        assert_eq!(v["fans"].as_array().unwrap().len(), 2);
    }
}
