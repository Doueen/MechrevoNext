//! ITE IT5571 PMC2 (EC mailbox at I/O 0x68 data / 0x6C command-status) access
//! through the installed `\\.\inpoutx64` driver.
//!
//! Verified on XINGYAO P916F (AMD STX, BIOS 1.15). Commands carry no ACK for
//! writes, so battery writes verify echo bytes AND read back state registers.

use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Storage::FileSystem::{CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, OPEN_EXISTING};
use windows::Win32::System::IO::DeviceIoControl;

const IOCTL_INB: u32 = 0x9C40_2004;
const IOCTL_OUTB: u32 = 0x9C40_2008;
const PORT_DATA: u16 = 0x68;
const PORT_CMD: u16 = 0x6C;
const STATUS_OBF: u8 = 0x01;
const STATUS_IBF: u8 = 0x02;
const TIMEOUT_MS: u64 = 1000;

/// Default T1 (stop-charging threshold) limits: keep within safe bounds so a
/// buggy caller cannot request deep-discharge hysteresis tricks.
pub const MIN_LIMIT_T1: u8 = 20;
pub const MAX_LIMIT_T1: u8 = 100;
pub const MIN_LIMIT_T2: u8 = 20;
pub const MAX_LIMIT_T2: u8 = 100;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct BatteryLimit {
    pub enabled: bool,
    /// T1: stop charging at this percentage.
    pub lower: u8,
    /// T2: above this percentage, discharging while plugged in is allowed.
    pub upper: u8,
}

/// Validate charge thresholds. `lower` (T1) is the main "stop charging at X%"
/// target and `upper` (T2) must be >= lower so plugged-in discharge behavior
/// stays predictable. Passing `enabled=false` still stores the thresholds.
pub fn validate_battery_limit(enabled: bool, lower: u8, upper: u8) -> Result<(), String> {
    if !(MIN_LIMIT_T1..=MAX_LIMIT_T1).contains(&lower) {
        return Err(format!("lower (T1) must be {MIN_LIMIT_T1}..={MAX_LIMIT_T1}, got {lower}"));
    }
    if !(MIN_LIMIT_T2..=MAX_LIMIT_T2).contains(&upper) || upper < lower {
        return Err(format!(
            "upper (T2) must be >= lower ({lower}) and <= {MAX_LIMIT_T2}, got {upper}"
        ));
    }
    let _ = enabled;
    Ok(())
}

pub trait Pm2Io {
    fn inb(&mut self, port: u16) -> Result<u8>;
    fn outb(&mut self, port: u16, val: u8) -> Result<()>;
    fn sleep_ms(&mut self, ms: u64);
}

pub struct Inpoutx64 {
    handle: HANDLE,
}

impl Inpoutx64 {
    pub fn open() -> Result<Self> {
        let path: Vec<u16> = r"\\.\inpoutx64".encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            let handle = CreateFileW(
                PCWSTR(path.as_ptr()),
                0xC000_0000, // GENERIC_READ | GENERIC_WRITE
                FILE_SHARE_READ,
                None,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                None,
            )
            .context("open \\\\.\\inpoutx64 failed")?;
            Ok(Self { handle })
        }
    }
}

impl Drop for Inpoutx64 {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.handle);
        }
    }
}

impl Pm2Io for Inpoutx64 {
    fn inb(&mut self, port: u16) -> Result<u8> {
        let inbuf = port.to_le_bytes();
        let mut outbuf = [0u8; 16];
        let mut returned = 0u32;
        unsafe {
            DeviceIoControl(
                self.handle,
                IOCTL_INB,
                Some(inbuf.as_ptr() as *const _),
                inbuf.len() as u32,
                Some(outbuf.as_mut_ptr() as *mut _),
                outbuf.len() as u32,
                Some(&mut returned),
                None,
            )
            .context("DeviceIoControl(inb)")?;
        }
        Ok(outbuf[0])
    }

    fn outb(&mut self, port: u16, val: u8) -> Result<()> {
        let inbuf = [port as u8, (port >> 8) as u8, val];
        let mut outbuf = [0u8; 16];
        let mut returned = 0u32;
        unsafe {
            DeviceIoControl(
                self.handle,
                IOCTL_OUTB,
                Some(inbuf.as_ptr() as *const _),
                inbuf.len() as u32,
                Some(outbuf.as_mut_ptr() as *mut _),
                outbuf.len() as u32,
                Some(&mut returned),
                None,
            )
            .context("DeviceIoControl(outb)")?;
        }
        Ok(())
    }

    fn sleep_ms(&mut self, ms: u64) {
        std::thread::sleep(std::time::Duration::from_millis(ms));
    }
}

pub struct Pm2<T: Pm2Io> {
    io: T,
}

impl Pm2<Inpoutx64> {
    pub fn open() -> Result<Self> {
        Ok(Self { io: Inpoutx64::open()? })
    }
}

impl<T: Pm2Io> Pm2<T> {
    pub fn with_io(io: T) -> Self {
        Self { io }
    }

    fn wait_status(&mut self, mask: u8, expected: u8) -> Result<()> {
        for _ in 0..(TIMEOUT_MS / 2) {
            let st = self.io.inb(PORT_CMD)?;
            if st != 0xFF && (st & mask) == expected {
                return Ok(());
            }
            self.io.sleep_ms(2);
        }
        bail!("PM2 timeout waiting status mask={mask:#x} expected={expected:#x}")
    }

    pub fn exchange(&mut self, cmd: u8, param: u8, expect_resp: bool) -> Result<Option<u8>> {
        self.wait_status(STATUS_IBF, 0)?;
        if self.io.inb(PORT_CMD)? & STATUS_OBF != 0 {
            let _ = self.io.inb(PORT_DATA)?;
            self.io.sleep_ms(5);
            if self.io.inb(PORT_CMD)? & (STATUS_IBF | STATUS_OBF) != 0 {
                bail!("PM2 not idle after draining stale OBF");
            }
        }
        self.io.outb(PORT_CMD, cmd)?;
        self.wait_status(STATUS_IBF, 0)?;
        self.io.outb(PORT_DATA, param)?;
        if !expect_resp {
            self.wait_status(STATUS_IBF, 0)?;
            return Ok(None);
        }
        self.wait_status(STATUS_OBF, STATUS_OBF)?;
        Ok(Some(self.io.inb(PORT_DATA)?))
    }

    pub fn query(&mut self, cmd: u8, param: u8) -> Result<u8> {
        self.exchange(cmd, param, true)?
            .ok_or_else(|| anyhow!("PM2 query missing response"))
    }

    pub fn command(&mut self, cmd: u8, param: u8) -> Result<()> {
        self.exchange(cmd, param, false).map(|_| ())
    }

    pub fn read_rpm(&mut self, fan: u8) -> Result<u16> {
        let (lo_cmd, hi_cmd) = match fan {
            0 => (0x18, 0x19),
            1 => (0x16, 0x17),
            _ => bail!("fan index must be 0 or 1"),
        };
        let mut last = (0u8, 0u8);
        for _ in 0..3 {
            let h1 = self.query(0xD5, hi_cmd)?;
            let lo = self.query(0xD5, lo_cmd)?;
            let h2 = self.query(0xD5, hi_cmd)?;
            last = (lo, h2);
            if h1 == h2 {
                break;
            }
        }
        Ok(u16::from_le_bytes([last.0, last.1]))
    }

    /// Percent (10..=100) applied to BOTH fans via D6. Callers must validate
    /// percent bounds before calling; raw conversion is percent * 255 / 100.
    pub fn set_pwm_percent(&mut self, percent: u8) -> Result<()> {
        if !(10..=100).contains(&percent) {
            bail!("pwm percent out of safe range 10..=100: {percent}");
        }
        let raw = crate::fan_curve::percent_to_raw(percent);
        self.command(0xD6, raw)
    }

    pub fn restore_auto(&mut self) -> Result<()> {
        self.command(0xD5, 0x10)
    }

    pub fn read_battery_limit(&mut self) -> Result<BatteryLimit> {
        let enabled = self.query(0xF1, 0x12)? != 0;
        let lower = self.query(0xF1, 0x13)?;
        let upper = self.query(0xF1, 0x14)?;
        Ok(BatteryLimit { enabled, lower, upper })
    }

    pub fn write_battery_thresholds_raw(&mut self, lower: u8, upper: u8) -> Result<()> {
        self.command(0xF1, 0x10)?;
        let echo_hi = self.query(0xF3, upper)?;
        if echo_hi != upper {
            bail!("F3 echo {echo_hi} != {upper}");
        }
        let echo_lo = self.query(0xF2, lower)?;
        if echo_lo != lower {
            bail!("F2 echo {echo_lo} != {lower}");
        }
        Ok(())
    }

    /// Apply battery charge limit with snapshot + readback + rollback on error.
    /// When `enabled` is true, callers should leave a hysteresis gap (`upper > lower`,
    /// e.g. `80/95` on P916F-STX; `T2=100` with high `T1` can latch charging off).
    /// To disable protection, call `disable_battery_limit()` (restores 100/100).
    pub fn set_battery_limit(&mut self, enabled: bool, lower: u8, upper: u8) -> Result<BatteryLimit> {
        validate_battery_limit(enabled, lower, upper).map_err(|e| anyhow!(e))?;
        let before = self.read_battery_limit()?;
        let target = BatteryLimit { enabled, lower, upper };
        let res = (|| -> Result<BatteryLimit> {
            self.write_battery_thresholds_raw(lower, upper)?;
            if enabled {
                self.command(0xF1, 0x11)?;
            }
            let after = self.read_battery_limit()?;
            if after != target {
                bail!("battery limit readback {after:?} != target {target:?}");
            }
            Ok(after)
        })();
        if res.is_err() {
            let _ = self.restore_battery_limit(before);
        }
        res
    }

    pub fn disable_battery_limit(&mut self) -> Result<BatteryLimit> {
        // P916F (ITE IT5571) latches "hold" when thresholds are 0/0 even after F1 10.
        // Restore full-charge thresholds 100/100 with protection disabled so normal
        // charging to 100% resumes immediately.
        let before = self.read_battery_limit()?;
        let target = BatteryLimit { enabled: false, lower: 100, upper: 100 };
        let res = (|| -> Result<BatteryLimit> {
            self.write_battery_thresholds_raw(100, 100)?;
            let after = self.read_battery_limit()?;
            if after != target {
                bail!("battery disable readback mismatch: {after:?}");
            }
            Ok(after)
        })();
        if res.is_err() {
            let _ = self.restore_battery_limit(before);
        }
        res
    }

    pub fn restore_battery_limit(&mut self, snap: BatteryLimit) -> Result<()> {
        if !snap.enabled && snap.lower == 0 && snap.upper == 0 {
            // Avoid the 0/0 hold latch on P916F.
            return self.disable_battery_limit().map(|_| ());
        }
        self.write_battery_thresholds_raw(snap.lower, snap.upper)?;
        if snap.enabled {
            self.command(0xF1, 0x11)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn battery_limit_validation_bounds() {
        assert!(validate_battery_limit(true, 80, 100).is_ok());
        assert!(validate_battery_limit(false, 20, 20).is_ok());
        assert!(validate_battery_limit(true, 19, 100).is_err());
        assert!(validate_battery_limit(true, 80, 79).is_err());
        assert!(validate_battery_limit(true, 80, 101).is_err());
    }

    struct MockIo {
        status_reads: Vec<u8>,
        data_reads: Vec<u8>,
        writes: Vec<(u16, u8)>,
    }

    impl Pm2Io for MockIo {
        fn inb(&mut self, port: u16) -> Result<u8> {
            if port == PORT_CMD {
                Ok(self.status_reads.pop().unwrap_or(0))
            } else {
                Ok(self.data_reads.pop().unwrap_or(0))
            }
        }
        fn outb(&mut self, port: u16, val: u8) -> Result<()> {
            self.writes.push((port, val));
            Ok(())
        }
        fn sleep_ms(&mut self, _ms: u64) {}
    }

    #[test]
    fn pm2_exchange_handshake_writes_cmd_then_param() {
        let mock = MockIo {
            status_reads: vec![0, 0],
            data_reads: vec![],
            writes: vec![],
        };
        let mut pm2 = Pm2::with_io(mock);
        pm2.command(0xD5, 0x10).unwrap();
        assert_eq!(pm2.io.writes, vec![(PORT_CMD, 0xD5), (PORT_DATA, 0x10)]);
    }
}
