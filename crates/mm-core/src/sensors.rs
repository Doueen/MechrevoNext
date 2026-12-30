//! User-mode sensors (no elevation required).

use serde::Serialize;
use windows::Win32::Foundation::FILETIME;
use windows::Win32::Graphics::Gdi::{
    EnumDisplaySettingsW, DEVMODEW, ENUM_CURRENT_SETTINGS,
};
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows::Win32::System::Threading::GetSystemTimes;

#[derive(Debug, Clone, Serialize)]
pub struct MemInfo {
    pub total_mb: u64,
    pub used_mb: u64,
    pub load_percent: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct PowerInfo {
    /// true = AC online
    pub ac_online: bool,
    /// battery %, 0..100 (255 = unknown)
    pub battery_percent: u8,
    /// charging / full flags as reported by Windows
    pub charging: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct DisplayInfo {
    pub width: u32,
    pub height: u32,
    pub refresh_hz: u32,
    pub bpp: u32,
}

pub fn memory() -> Option<MemInfo> {
    unsafe {
        let mut st = MEMORYSTATUSEX {
            dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
            ..Default::default()
        };
        GlobalMemoryStatusEx(&mut st).ok()?;
        let total_mb = st.ullTotalPhys / (1024 * 1024);
        let used_mb = (st.ullTotalPhys - st.ullAvailPhys) / (1024 * 1024);
        Some(MemInfo {
            total_mb,
            used_mb,
            load_percent: st.dwMemoryLoad,
        })
    }
}

pub fn power() -> Option<PowerInfo> {
    unsafe {
        let mut st = SYSTEM_POWER_STATUS::default();
        GetSystemPowerStatus(&mut st).ok()?;
        // BatteryLifePercent is 255 when unknown; normalize to 0 for UI display.
        let pct = if st.BatteryLifePercent == u8::MAX { 0 } else { st.BatteryLifePercent };
        Some(PowerInfo {
            ac_online: st.ACLineStatus == 1,
            battery_percent: pct,
            charging: (st.BatteryFlag & 8) != 0,
        })
    }
}

pub fn display() -> Option<DisplayInfo> {
    let mut dm = DEVMODEW {
        dmSize: std::mem::size_of::<DEVMODEW>() as u16,
        ..Default::default()
    };
    let ok = unsafe { EnumDisplaySettingsW(None, ENUM_CURRENT_SETTINGS, &mut dm) }.as_bool();
    let local = if ok {
        Some(DisplayInfo {
            width: dm.dmPelsWidth,
            height: dm.dmPelsHeight,
            refresh_hz: dm.dmDisplayFrequency,
            bpp: dm.dmBitsPerPel,
        })
    } else {
        None
    };
    // A session-0 service always gets the 1024x768 default from
    // EnumDisplaySettings; ask WMI for the real desktop mode instead (cached).
    if let Some(d) = &local {
        if !(d.width == 1024 && d.height == 768) {
            return local;
        }
    }
    match cached_wmi_display() {
        Some((w, h, hz)) => Some(DisplayInfo {
            width: w,
            height: h,
            refresh_hz: hz,
            bpp: local.as_ref().map(|d| d.bpp).unwrap_or(32),
        }),
        None => local,
    }
}

/// `Win32_VideoController` query is ~50 ms, so keep the answer for 10 s.
type DisplayTriple = (u32, u32, u32);

fn cached_wmi_display() -> Option<DisplayTriple> {
    type CachedDisplay = (Instant, Option<DisplayTriple>);
    use std::sync::{Mutex, OnceLock};
    use std::time::{Duration, Instant};
    static CACHE: OnceLock<Mutex<Option<CachedDisplay>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(None));
    let mut guard = cache.lock().ok()?;
    if let Some((at, val)) = *guard {
        if at.elapsed() < Duration::from_secs(10) {
            return val;
        }
    }
    let val = crate::wmi::video_controller_display();
    *guard = Some((Instant::now(), val));
    val
}

fn ft_to_u64(ft: FILETIME) -> u64 {
    ((ft.dwHighDateTime as u64) << 32) | ft.dwLowDateTime as u64
}

/// CPU usage in percent (0..100), measured over a short sampling window.
/// Must be called from a context where a ~200ms sleep is acceptable.
pub fn cpu_usage(sample_ms: u64) -> Option<f32> {
    unsafe {
        let (mut idle_a, mut kern_a, mut user_a) =
            (FILETIME::default(), FILETIME::default(), FILETIME::default());
        GetSystemTimes(Some(&mut idle_a), Some(&mut kern_a), Some(&mut user_a)).ok()?;
        std::thread::sleep(std::time::Duration::from_millis(sample_ms));
        let (mut idle_b, mut kern_b, mut user_b) =
            (FILETIME::default(), FILETIME::default(), FILETIME::default());
        GetSystemTimes(Some(&mut idle_b), Some(&mut kern_b), Some(&mut user_b)).ok()?;

        let idle = ft_to_u64(idle_b).saturating_sub(ft_to_u64(idle_a));
        let kern = ft_to_u64(kern_b).saturating_sub(ft_to_u64(kern_a));
        let user = ft_to_u64(user_b).saturating_sub(ft_to_u64(user_a));
        // kernel time includes idle time
        let total = kern + user;
        if total == 0 {
            return None;
        }
        Some(((total.saturating_sub(idle)) as f64 / total as f64 * 100.0) as f32)
    }
}

/// Incremental system CPU usage sampler. After a short warmup sample, each
/// subsequent call measures the interval since the previous call (non-blocking),
/// avoiding 150 ms sleeps inside the request worker.
pub struct CpuSampler {
    prev: Option<(u64, u64, u64)>,
}

impl Default for CpuSampler {
    fn default() -> Self {
        Self::new()
    }
}

impl CpuSampler {
    pub fn new() -> Self {
        Self { prev: None }
    }

    fn times() -> Option<(u64, u64, u64)> {
        unsafe {
            let (mut idle, mut kern, mut user) = (FILETIME::default(), FILETIME::default(), FILETIME::default());
            GetSystemTimes(Some(&mut idle), Some(&mut kern), Some(&mut user)).ok()?;
            Some((ft_to_u64(idle), ft_to_u64(kern), ft_to_u64(user)))
        }
    }

    pub fn sample(&mut self) -> Option<f32> {
        let now = Self::times()?;
        let prev = self.prev.replace(now);
        let Some((i0, k0, u0)) = prev else {
            return cpu_usage(100);
        };
        Self::usage_between((i0, k0, u0), now)
    }

    pub fn usage_between(a: (u64, u64, u64), b: (u64, u64, u64)) -> Option<f32> {
        let idle = b.0.saturating_sub(a.0);
        let kern = b.1.saturating_sub(a.1);
        let user = b.2.saturating_sub(a.2);
        let total = kern + user;
        if total == 0 {
            return None;
        }
        let busy = total.saturating_sub(idle) as f64 / total as f64 * 100.0;
        Some(busy.clamp(0.0, 100.0) as f32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_usage_between_handles_busy_and_idle() {
        // kernel includes idle: idle delta 60, kern delta 100, user delta 50 -> total 150, busy 90 -> 60%
        assert_eq!(CpuSampler::usage_between((100, 200, 300), (160, 300, 350)), Some(60.0));
        assert_eq!(CpuSampler::usage_between((0, 0, 0), (0, 0, 0)), None);
        assert_eq!(CpuSampler::usage_between((10, 20, 30), (5, 15, 25)), None);
    }
}
