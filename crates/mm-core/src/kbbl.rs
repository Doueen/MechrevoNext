//! Keyboard backlight level (`KBBL`) via the EC H2RAM shared-memory window.
//!
//! On P916F-STX (IT5571 EC, BIOS 1.15), H2RAM physical window `0xFEEC2300`
//! mirrors EC XRAM `0x0300..0x03FF`. Offset `0x33` (`KBBL`) is 0/1/2:
//! EC firmware routine `0x9F77` maps it to backlight PWM `0x00 / 0x7F / 0xFF`.
//! Writing `KBBL` here does not use the `0x62/0x66` ACPI EC command port, so it
//! does not contend with `ACPI.sys` or with the PMC2 (`0x68/0x6C`) worker.

use anyhow::{bail, Context, Result};
use std::time::Duration;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, OPEN_EXISTING,
};
use windows::Win32::System::IO::DeviceIoControl;

const IOCTL_MAP_PHYS: u32 = 0x9C40_201C;
const IOCTL_UNMAP_PHYS: u32 = 0x9C40_2020;
const H2RAM_PHYS_BASE: u64 = 0xFEEC_2300;
const H2RAM_SIZE: usize = 0x100;
const OFFSET_KBBL: usize = 0x33;

pub const KB_LEVEL_MIN: u8 = 0;
pub const KB_LEVEL_MAX: u8 = 2;

pub fn validate_kb_backlight(level: u8) -> Result<(), String> {
    if level > KB_LEVEL_MAX {
        return Err(format!(
            "kb_backlight level must be 0..={KB_LEVEL_MAX} (got {level})"
        ));
    }
    Ok(())
}

pub struct KbBacklight {
    handle: HANDLE,
    section: u64,
    va: *mut u8,
}

// The mapping is only touched by mmd's single worker thread.
unsafe impl Send for KbBacklight {}

impl KbBacklight {
    pub fn open() -> Result<Self> {
        let path: Vec<u16> = r"\\.\inpoutx64"
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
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
            .context("open \\\\.\\inpoutx64 for H2RAM failed")?;

            let mut in_buf = [0u8; 48];
            in_buf[8..16].copy_from_slice(&(H2RAM_SIZE as u64).to_le_bytes());
            in_buf[16..24].copy_from_slice(&H2RAM_PHYS_BASE.to_le_bytes());
            let mut out_buf = [0u8; 48];
            let mut returned = 0u32;
            let map_res = DeviceIoControl(
                handle,
                IOCTL_MAP_PHYS,
                Some(in_buf.as_ptr() as *const _),
                in_buf.len() as u32,
                Some(out_buf.as_mut_ptr() as *mut _),
                out_buf.len() as u32,
                Some(&mut returned),
                None,
            );
            let section = u64::from_le_bytes(out_buf[0..8].try_into().unwrap());
            let va_u64 = u64::from_le_bytes(out_buf[24..32].try_into().unwrap());
            if map_res.is_err() || va_u64 == 0 {
                let _ = CloseHandle(handle);
                bail!("H2RAM MapPhysToLinear failed: {map_res:?}, va={va_u64:#x}");
            }
            Ok(Self {
                handle,
                section,
                va: va_u64 as *mut u8,
            })
        }
    }

    pub fn read_level(&self) -> Result<u8> {
        unsafe {
            let val = self.va.add(OFFSET_KBBL).read_volatile();
            if val > KB_LEVEL_MAX {
                bail!("unexpected KBBL byte value {val} at H2RAM+0x33");
            }
            Ok(val)
        }
    }

    pub fn set_level(&mut self, level: u8) -> Result<u8> {
        validate_kb_backlight(level).map_err(|e| anyhow::anyhow!(e))?;
        unsafe {
            self.va.add(OFFSET_KBBL).write_volatile(level);
        }
        for _ in 0..10 {
            if let Ok(cur) = self.read_level() {
                if cur == level {
                    return Ok(cur);
                }
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let cur = self.read_level()?;
        bail!("kb_backlight readback {cur} != target {level}");
    }
}

impl Drop for KbBacklight {
    fn drop(&mut self) {
        unsafe {
            let mut in_buf = [0u8; 48];
            in_buf[0..8].copy_from_slice(&self.section.to_le_bytes());
            in_buf[24..32].copy_from_slice(&(self.va as usize as u64).to_le_bytes());
            let _ = DeviceIoControl(
                self.handle,
                IOCTL_UNMAP_PHYS,
                Some(in_buf.as_ptr() as *const _),
                in_buf.len() as u32,
                None,
                0,
                None,
                None,
            );
            let _ = CloseHandle(self.handle);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kb_level_bounds() {
        for ok in 0u8..=2 {
            assert!(validate_kb_backlight(ok).is_ok());
        }
        for bad in [3u8, 10, 255] {
            assert!(validate_kb_backlight(bad).is_err());
        }
    }
}
