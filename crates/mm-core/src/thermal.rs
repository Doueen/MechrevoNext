//! Thermal zone temperature via root\WMI MSAcpi_ThermalZoneTemperature.
//! Requires an elevated (administrator/SYSTEM) token on Windows 11.

use anyhow::{anyhow, Context, Result};
use windows::core::BSTR;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoSetProxyBlanket, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
    EOAC_NONE, RPC_C_AUTHN_LEVEL_CALL, RPC_C_IMP_LEVEL_IMPERSONATE,
};
use windows::Win32::System::Rpc::{RPC_C_AUTHN_WINNT, RPC_C_AUTHZ_NONE};
use windows::Win32::System::Variant::{VARIANT, VT_I4, VT_UI4};
use windows::Win32::System::Wmi::{
    IEnumWbemClassObject, IWbemClassObject, IWbemContext, IWbemLocator, WbemLocator,
    WBEM_FLAG_FORWARD_ONLY, WBEM_FLAG_RETURN_IMMEDIATELY, WBEM_INFINITE,
};

/// Return the hottest ACPI thermal zone temperature in Celsius, if readable.
pub fn thermal_zone_celsius() -> Result<Option<f32>> {
    unsafe {
        let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
        if hr.is_err() && hr.0 != 0x8001_0106u32 as i32 {
            return Err(anyhow!("CoInitializeEx failed: {:#x}", hr.0));
        }
        let locator: IWbemLocator = CoCreateInstance(&WbemLocator, None, CLSCTX_INPROC_SERVER)
            .context("CoCreateInstance(WbemLocator)")?;
        let ns = BSTR::from("ROOT\\WMI");
        let empty = BSTR::new();
        let services = locator
            .ConnectServer(&ns, &empty, &empty, &empty, 0, &empty, None::<&IWbemContext>)
            .context("ConnectServer(ROOT\\WMI)")?;
        CoSetProxyBlanket(
            &services,
            RPC_C_AUTHN_WINNT,
            RPC_C_AUTHZ_NONE,
            windows::core::PCWSTR::null(),
            RPC_C_AUTHN_LEVEL_CALL,
            RPC_C_IMP_LEVEL_IMPERSONATE,
            None,
            EOAC_NONE,
        )?;
        let q = BSTR::from("SELECT * FROM MSAcpi_ThermalZoneTemperature");
        let wql = BSTR::from("WQL");
        let en: IEnumWbemClassObject = services
            .ExecQuery(&wql, &q, WBEM_FLAG_FORWARD_ONLY | WBEM_FLAG_RETURN_IMMEDIATELY, None::<&IWbemContext>)
            .context("ExecQuery(MSAcpi_ThermalZoneTemperature)")?;

        let mut hottest: Option<f32> = None;
        loop {
            let mut objs: [Option<IWbemClassObject>; 1] = [None];
            let mut returned = 0u32;
            let hr = en.Next(WBEM_INFINITE, &mut objs, &mut returned);
            hr.ok().context("IEnumWbemClassObject::Next")?;
            if returned == 0 {
                break;
            }
            let Some(obj) = objs[0].take() else { break };
            let mut var = VARIANT::default();
            let name: Vec<u16> = "CurrentTemperature\0".encode_utf16().collect();
            if obj
                .Get(windows::core::PCWSTR(name.as_ptr()), 0, &mut var, None, None)
                .is_err()
            {
                continue;
            }
            let raw = {
                let vt = var.Anonymous.Anonymous.vt;
                if vt == VT_I4 {
                    var.Anonymous.Anonymous.Anonymous.lVal
                } else if vt == VT_UI4 {
                    var.Anonymous.Anonymous.Anonymous.ulVal as i32
                } else {
                    0
                }
            };
            if raw > 0 {
                let c = (raw as f32 / 10.0) - 273.15;
                hottest = Some(match hottest {
                    Some(h) if h >= c => h,
                    _ => c,
                });
            }
        }
        Ok(hottest)
    }
}
