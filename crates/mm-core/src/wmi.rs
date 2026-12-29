//! `root\WMI` -> `OemWMIMethod.OemWMIfun` (ACPI-WMI "WMAA" mailbox).
//!
//! Verified on MECHREVO XINGYAO Series (board P916F-STX, BIOS 1.07):
//!   class  : root\WMI  OemWMIMethod   (GUID ABBC0F5B-8EA1-11D1-A000-C90629100000)
//!   methods: OemWMIfun   (WmiMethodId 1)
//!            OemWMIfunEx (WmiMethodId 2)
//!   params : u8Input  : u8[64] (in)
//!            u32Resrved: u32   (out)
//!            u8Output  : u8[]  (out)
//!
//! Request layout (matching the MECHREVO WUJIE 14 2026 / Uniwill "WMCD"
//! dispatcher documented by zsr71/Mechrevo-Wujie14-2026-Fan-Monitor):
//!   u8Input[0] = main function id (MAFD)
//!   u8Input[1] = sub function id  (SUFD)
//!   u8Input[2] = argument
//!   u8Input[3..64] = 0
//! Response: u8Output[0] = status (0 = ok), u8Output[1..] = payload.
//!
//! Requires an elevated (administrator) token: non-admin calls fail with
//! WBEM_E_ACCESS_DENIED (0x80041003).

use std::ffi::c_void;

use anyhow::{anyhow, bail, Context, Result};
use windows::core::{BSTR, PCWSTR};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoSetProxyBlanket, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
    EOAC_NONE, RPC_C_AUTHN_LEVEL_CALL, RPC_C_IMP_LEVEL_IMPERSONATE,
};
use windows::Win32::System::Ole::{
    SafeArrayAccessData, SafeArrayCreateVector, SafeArrayGetLBound, SafeArrayGetUBound,
    SafeArrayUnaccessData,
};
use windows::Win32::System::Rpc::{RPC_C_AUTHN_WINNT, RPC_C_AUTHZ_NONE};
use windows::Win32::System::Variant::{
    VARENUM, VARIANT, VARIANT_0, VARIANT_0_0, VARIANT_0_0_0, VT_ARRAY, VT_BSTR, VT_I4, VT_UI1,
    VT_UI4,
};
use windows::Win32::System::Wmi::{
    IWbemClassObject, IWbemContext, IWbemLocator, IWbemServices, WbemLocator,
    WBEM_FLAG_FORWARD_ONLY, WBEM_FLAG_RETURN_IMMEDIATELY, WBEM_FLAG_RETURN_WBEM_COMPLETE,
    WBEM_GENERIC_FLAG_TYPE, WBEM_INFINITE,
};

pub const WMI_NAMESPACE: &str = "ROOT\\WMI";
pub const WMI_CLASS: &str = "OemWMIMethod";
pub const WMI_METHOD: &str = "OemWMIfun";
/// `u8Input` must be exactly 64 bytes for this firmware.
pub const INPUT_LEN: usize = 64;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn pcw(s: &[u16]) -> PCWSTR {
    PCWSTR(s.as_ptr())
}

#[derive(Debug, Clone)]
pub struct WmiReply {
    /// `u8Output[0]` when present.
    pub status: u8,
    /// `u32Resrved` output parameter.
    pub reserved: u32,
    /// Full `u8Output` array.
    pub output: Vec<u8>,
}

impl WmiReply {
    /// Payload bytes after the status byte.
    pub fn payload(&self) -> &[u8] {
        self.output.get(1..).unwrap_or(&[])
    }
}

/// Bound WMI session to the OemWMIMethod instance.
pub struct OemWmi {
    services: IWbemServices,
    instance_path: BSTR,
    pub instance_name: String,
}

impl OemWmi {
    /// Connect to `root\WMI`, locate the `OemWMIMethod` instance.
    /// Fails with access denied on a non-elevated token.
    pub fn connect() -> Result<Self> {
        unsafe {
            let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
            // RPC_E_CHANGED_MODE is fine if COM was already initialized with another model.
            if hr.is_err() && hr.0 != 0x8001_0106u32 as i32 {
                return Err(anyhow!("CoInitializeEx failed: {:#x}", hr.0));
            }

            let locator: IWbemLocator =
                CoCreateInstance(&WbemLocator, None, CLSCTX_INPROC_SERVER)
                    .context("CoCreateInstance(WbemLocator)")?;
            let ns = BSTR::from(WMI_NAMESPACE);
            let empty = BSTR::new();
            let services = locator
                .ConnectServer(&ns, &empty, &empty, &empty, 0, &empty, None::<&IWbemContext>)
                .with_context(|| format!("ConnectServer({WMI_NAMESPACE})"))?;
            CoSetProxyBlanket(
                &services,
                RPC_C_AUTHN_WINNT,
                RPC_C_AUTHZ_NONE,
                PCWSTR::null(),
                RPC_C_AUTHN_LEVEL_CALL,
                RPC_C_IMP_LEVEL_IMPERSONATE,
                None,
                EOAC_NONE,
            )
            .context("CoSetProxyBlanket")?;

            let query = BSTR::from(format!("SELECT * FROM {WMI_CLASS}"));
            let wql = BSTR::from("WQL");
            let en = services
                .ExecQuery(
                    &wql,
                    &query,
                    WBEM_FLAG_FORWARD_ONLY | WBEM_FLAG_RETURN_IMMEDIATELY,
                    None::<&IWbemContext>,
                )
                .context("ExecQuery(OemWMIMethod)")?;

            let mut objs: [Option<IWbemClassObject>; 1] = [None];
            let mut returned = 0u32;
            let hr = en.Next(WBEM_INFINITE, &mut objs, &mut returned);
            hr.ok().context("IEnumWbemClassObject::Next")?;
            if returned == 0 || objs[0].is_none() {
                bail!("{WMI_CLASS} has no instances on this machine");
            }
            let obj = objs[0].take().unwrap();

            // __PATH
            let mut var = VARIANT::default();
            let n_path = wide("__PATH");
            obj.Get(pcw(&n_path), 0, &mut var, None, None)
                .context("Get(__PATH)")?;
            let path_str = variant_bstr(&var).context("__PATH is not a BSTR")?;
            let instance_path = BSTR::from(path_str);

            // InstanceName (best effort)
            let mut var2 = VARIANT::default();
            let n_name = wide("InstanceName");
            let instance_name = match obj.Get(pcw(&n_name), 0, &mut var2, None, None) {
                Ok(()) => variant_bstr(&var2).unwrap_or_else(|| "(unknown)".into()),
                Err(_) => "(unknown)".into(),
            };

            Ok(Self {
                services,
                instance_path,
                instance_name,
            })
        }
    }

    /// Call `OemWMIfun` with a 64-byte request buffer.
    pub fn call(&self, input: &[u8]) -> Result<WmiReply> {
        if input.len() > INPUT_LEN {
            bail!("u8Input must be <= {INPUT_LEN} bytes (got {})", input.len());
        }
        let mut buf = [0u8; INPUT_LEN];
        buf[..input.len()].copy_from_slice(input);

        unsafe {
            let mut class_obj: Option<IWbemClassObject> = None;
            self.services
                .GetObject(
                    &BSTR::from(WMI_CLASS),
                    WBEM_GENERIC_FLAG_TYPE(0),
                    None::<&IWbemContext>,
                    Some(&mut class_obj),
                    None,
                )
                .context("GetObject(OemWMIMethod class)")?;
            let class_obj = class_obj.ok_or_else(|| anyhow!("OemWMIMethod class object missing"))?;

            let mut in_sig: Option<IWbemClassObject> = None;
            let m_name = wide(WMI_METHOD);
            class_obj
                .GetMethod(pcw(&m_name), 0, &mut in_sig, std::ptr::null_mut())
                .with_context(|| format!("GetMethod({WMI_METHOD})"))?;
            let in_sig = in_sig.ok_or_else(|| anyhow!("{WMI_METHOD} input signature missing"))?;
            let in_params = in_sig
                .SpawnInstance(0)
                .with_context(|| format!("SpawnInstance({WMI_METHOD})"))?;

            // u8Input = SAFEARRAY(VT_UI1, 64)
            let sa = SafeArrayCreateVector(VT_UI1, 0, INPUT_LEN as u32);
            if sa.is_null() {
                bail!("SafeArrayCreateVector failed");
            }
            let mut pdata: *mut c_void = std::ptr::null_mut();
            SafeArrayAccessData(sa, &mut pdata).context("SafeArrayAccessData(in)")?;
            std::ptr::copy_nonoverlapping(buf.as_ptr(), pdata as *mut u8, INPUT_LEN);
            SafeArrayUnaccessData(sa).context("SafeArrayUnaccessData(in)")?;

            let v0 = VARIANT_0_0 {
                vt: VARENUM(VT_ARRAY.0 | VT_UI1.0),
                wReserved1: 0,
                wReserved2: 0,
                wReserved3: 0,
                Anonymous: VARIANT_0_0_0 { parray: sa },
            };
            let v_in = VARIANT {
                Anonymous: VARIANT_0 {
                    Anonymous: std::mem::ManuallyDrop::new(v0),
                },
            };

            let p_name = wide("u8Input");
            in_params
                .Put(pcw(&p_name), 0, &v_in, 0)
                .context("Put(u8Input)")?;

            // ExecMethod
            let mut out_params: Option<IWbemClassObject> = None;
            self.services
                .ExecMethod(
                    &self.instance_path,
                    &BSTR::from(WMI_METHOD),
                    WBEM_FLAG_RETURN_WBEM_COMPLETE,
                    None::<&IWbemContext>,
                    &in_params,
                    Some(&mut out_params),
                    None,
                )
                .with_context(|| format!("ExecMethod({WMI_METHOD})"))?;
            let out_params = out_params.ok_or_else(|| anyhow!("ExecMethod returned no out params"))?;
            // drop v_in now that Put() copied it (frees the SAFEARRAY)
            drop(v_in);

            // u8Output
            let mut v_out = VARIANT::default();
            let o_name = wide("u8Output");
            out_params
                .Get(pcw(&o_name), 0, &mut v_out, None, None)
                .context("Get(u8Output)")?;
            let output = variant_u8array(&v_out);

            // u32Resrved
            let mut v_res = VARIANT::default();
            let r_name = wide("u32Resrved");
            out_params
                .Get(pcw(&r_name), 0, &mut v_res, None, None)
                .context("Get(u32Resrved)")?;
            let reserved = variant_u32(&v_res);

            let status = output.first().copied().unwrap_or(0xFF);
            Ok(WmiReply {
                status,
                reserved,
                output,
            })
        }
    }

    /// Read-only convenience: fan information request.
    /// MAFD=2, SUFD=1, arg=fan index (0/1) -> payload [low, high] = RPM.
    pub fn fan_rpm(&self, index: u8) -> Result<u16> {
        let mut req = [0u8; INPUT_LEN];
        req[0] = 2;
        req[1] = 1;
        req[2] = index;
        let r = self.call(&req)?;
        if r.payload().len() < 2 {
            bail!(
                "fan{}: short reply (status={} len={})",
                index + 1,
                r.status,
                r.output.len()
            );
        }
        Ok(u16::from_le_bytes([r.payload()[0], r.payload()[1]]))
    }

    /// Read-only: platform function "get performance mode" (MAFD=3, SUFD=9).
    pub fn performance_mode(&self) -> Result<u8> {
        let mut req = [0u8; INPUT_LEN];
        req[0] = 3;
        req[1] = 9;
        req[2] = 0;
        let r = self.call(&req)?;
        if r.payload().is_empty() {
            bail!("mode: short reply (status={} len={})", r.status, r.output.len());
        }
        Ok(r.payload()[0])
    }
}

fn variant_bstr(var: &VARIANT) -> Option<String> {
    unsafe {
        if var.Anonymous.Anonymous.vt != VT_BSTR {
            return None;
        }
        let b: &BSTR = &var.Anonymous.Anonymous.Anonymous.bstrVal;
        Some(b.to_string())
    }
}

fn variant_u8array(var: &VARIANT) -> Vec<u8> {
    unsafe {
        let vt = var.Anonymous.Anonymous.vt;
        if vt.0 != (VT_ARRAY.0 | VT_UI1.0) {
            return Vec::new();
        }
        let sa = var.Anonymous.Anonymous.Anonymous.parray;
        if sa.is_null() {
            return Vec::new();
        }
        let lo = SafeArrayGetLBound(sa, 1).unwrap_or(0);
        let hi = match SafeArrayGetUBound(sa, 1) {
            Ok(v) => v,
            Err(_) => return Vec::new(),
        };
        if hi < lo {
            return Vec::new();
        }
        let len = (hi - lo + 1) as usize;
        let mut pdata: *mut c_void = std::ptr::null_mut();
        if SafeArrayAccessData(sa, &mut pdata).is_err() {
            return Vec::new();
        }
        let out = std::slice::from_raw_parts(pdata as *const u8, len).to_vec();
        let _ = SafeArrayUnaccessData(sa);
        out
    }
}

fn variant_u32(var: &VARIANT) -> u32 {
    unsafe {
        let vt = var.Anonymous.Anonymous.vt;
        if vt == VT_I4 {
            var.Anonymous.Anonymous.Anonymous.lVal as u32
        } else if vt == VT_UI4 {
            var.Anonymous.Anonymous.Anonymous.ulVal
        } else {
            0
        }
    }
}

/// Format a request buffer for logs.
pub fn hex(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(" ")
}


