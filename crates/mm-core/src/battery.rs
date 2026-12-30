//! Battery charge/discharge power via root\WMI `BatteryStatus`
//! (ChargeRate / DischargeRate in mW, Voltage in mV).

use anyhow::{anyhow, Context, Result};
use windows::core::BSTR;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoSetProxyBlanket, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
    EOAC_NONE, RPC_C_AUTHN_LEVEL_CALL, RPC_C_IMP_LEVEL_IMPERSONATE,
};
use windows::Win32::System::Rpc::{RPC_C_AUTHN_WINNT, RPC_C_AUTHZ_NONE};
use windows::Win32::System::Variant::{VARIANT, VT_I4, VT_UI4};
use windows::Win32::System::Wmi::{
    IWbemServices, WbemLocator, IWbemLocator, WBEM_FLAG_FORWARD_ONLY, WBEM_FLAG_RETURN_IMMEDIATELY,
    WBEM_INFINITE,
};

pub struct BatterySensor {
    services: IWbemServices,
}

unsafe fn read_u32_prop(obj: &windows::Win32::System::Wmi::IWbemClassObject, name: &str) -> u32 {
    let wname: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    let mut var = VARIANT::default();
    if obj
        .Get(windows::core::PCWSTR(wname.as_ptr()), 0, &mut var, None, None)
        .is_err()
    {
        return 0;
    }
    let vt = var.Anonymous.Anonymous.vt;
    if vt == VT_I4 {
        let v = var.Anonymous.Anonymous.Anonymous.lVal;
        if v > 0 { v as u32 } else { 0 }
    } else if vt == VT_UI4 {
        var.Anonymous.Anonymous.Anonymous.ulVal
    } else {
        0
    }
}

impl BatterySensor {
    pub fn new() -> Result<Self> {
        unsafe {
            let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
            if hr.is_err() && hr.0 != 0x8001_0106u32 as i32 {
                return Err(anyhow!("CoInitializeEx failed: {:#x}", hr.0));
            }
            let locator: IWbemLocator =
                CoCreateInstance(&WbemLocator, None, CLSCTX_INPROC_SERVER)
                    .context("CoCreateInstance(WbemLocator)")?;
            let ns = BSTR::from("ROOT\\WMI");
            let empty = BSTR::new();
            let services = locator
                .ConnectServer(&ns, &empty, &empty, &empty, 0, &empty, None)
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
            Ok(Self { services })
        }
    }

    /// Returns (power_w, charging, discharging, voltage_v).
    /// `power_w` > 0 when charging, < 0 when discharging, 0 when held/full.
    pub fn sample(&self) -> Result<(f32, bool, bool, f32)> {
        unsafe {
            let q = BSTR::from("SELECT ChargeRate, DischargeRate, Voltage, Charging, Discharging FROM BatteryStatus");
            let wql = BSTR::from("WQL");
            let en = self
                .services
                .ExecQuery(&wql, &q, WBEM_FLAG_FORWARD_ONLY | WBEM_FLAG_RETURN_IMMEDIATELY, None)
                .context("ExecQuery(BatteryStatus)")?;
            let mut objs: [Option<windows::Win32::System::Wmi::IWbemClassObject>; 1] = [None];
            let mut returned = 0u32;
            en.Next(WBEM_INFINITE, &mut objs, &mut returned).ok()
                .context("IEnumWbemClassObject::Next")?;
            let Some(obj) = objs[0].take() else {
                return Err(anyhow!("no BatteryStatus instance"));
            };
            let charge_mw = read_u32_prop(&obj, "ChargeRate");
            let discharge_mw = read_u32_prop(&obj, "DischargeRate");
            let voltage_mv = read_u32_prop(&obj, "Voltage");

            let bool_prop = |name: &str| -> bool {
                let wname: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
                let mut var = VARIANT::default();
                if obj
                    .Get(windows::core::PCWSTR(wname.as_ptr()), 0, &mut var, None, None)
                    .is_ok()
                {
                    let vt = var.Anonymous.Anonymous.vt;
                    if vt == VT_I4 {
                        return var.Anonymous.Anonymous.Anonymous.lVal != 0;
                    }
                }
                false
            };
            let discharging_flag = bool_prop("Discharging");
            let charging_flag = bool_prop("Charging");
            let discharging = discharging_flag || (!discharging_flag && !charging_flag && discharge_mw > 0);
            let charging = !discharging && (charging_flag || charge_mw > 0);
            let mw = if discharge_mw > 0 {
                discharge_mw
            } else {
                charge_mw
            };
            let power_w = if discharging {
                -(mw as f32 / 1000.0)
            } else if charging || charge_mw > 0 {
                mw as f32 / 1000.0
            } else {
                0.0
            };
            let power_w = (power_w * 10.0).round() / 10.0;
            let voltage_v = ((voltage_mv as f32 / 1000.0) * 100.0).round() / 100.0;
            Ok((power_w, charging, discharging, voltage_v))
        }
    }
}
