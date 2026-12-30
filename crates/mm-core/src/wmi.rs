//! `root\WMI` -> `OemWMIMethod.OemWMIfun` (ACPI-WMI "WMAA" mailbox).
//!
//! Verified on MECHREVO XINGYAO Series (board P916F-STX, BIOS 1.15):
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
//! Response: u8Output[0] = status (0 = ok) for reads, u8Output[1..] = payload.
//! Some setters (notably SPFM) return an internal ECMD code in u8Output[0]
//! instead of 0, so setters are verified by reading the value back.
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
        let exec_result = self
            .services
                .ExecMethod(
                    &self.instance_path,
                    &BSTR::from(WMI_METHOD),
                    WBEM_FLAG_RETURN_WBEM_COMPLETE,
                    None::<&IWbemContext>,
                    &in_params,
                    Some(&mut out_params),
                    None,
                )
            .with_context(|| format!("ExecMethod({WMI_METHOD})"));
        // `Put` copies the input SAFEARRAY; always release our VARIANT copy,
        // including on the error path (`?` must not run before this drop).
        drop(v_in);
        exec_result?;
            let out_params = out_params.ok_or_else(|| anyhow!("ExecMethod returned no out params"))?;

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
        if r.status != 0 {
            bail!("fan{}: WMAA status={:#04x}", index + 1, r.status);
        }
        if r.payload().len() < 2 {
            bail!("fan{}: short reply (len={})", index + 1, r.output.len());
        }
        Ok(u16::from_le_bytes([r.payload()[0], r.payload()[1]]))
    }

    /// Generic WMAA request: [MFID, SFID, arg] padded to 64 bytes.
    pub fn cmd(&self, mfid: u8, sfid: u8, arg: u8) -> Result<WmiReply> {
        let mut req = [0u8; INPUT_LEN];
        req[0] = mfid;
        req[1] = sfid;
        req[2] = arg;
        self.call(&req)
    }

    /// Read a single result byte at reply offset 1.
    fn byte1(&self, mfid: u8, sfid: u8, arg: u8) -> Result<u8> {
        let r = self.cmd(mfid, sfid, arg)?;
        if r.status != 0 {
            bail!("WMAA {mfid:#04x}/{sfid:#04x} failed: status={:#04x}", r.status);
        }
        r.payload().first().copied().ok_or_else(|| anyhow!("short reply"))
    }

    /// Read a little-endian word at reply offset 1.
    fn word1(&self, mfid: u8, sfid: u8, arg: u8) -> Result<u16> {
        let r = self.cmd(mfid, sfid, arg)?;
        if r.status != 0 {
            bail!("WMAA {mfid:#04x}/{sfid:#04x} failed: status={:#04x}", r.status);
        }
        let p = r.payload();
        if p.len() < 2 {
            bail!("short reply");
        }
        Ok(u16::from_le_bytes([p[0], p[1]]))
    }

    /// GVER (0x01/0x01): interface version, DWORD at reply offset 1.
    pub fn interface_version(&self) -> Result<u32> {
        let r = self.cmd(0x01, 0x01, 0)?;
        if r.status != 0 {
            bail!("GVER failed: status={:#04x}", r.status);
        }
        let p = r.payload();
        if p.len() < 4 {
            bail!("GVER short reply");
        }
        Ok(u32::from_le_bytes([p[0], p[1], p[2], p[3]]))
    }

    /// GWLS (0x03/0x01): Windows-key lock state.
    pub fn win_lock(&self) -> Result<u8> { self.byte1(0x03, 0x01, 0) }
    fn set_and_verify(&self, mfid: u8, sfid: u8, arg: u8, check: impl FnOnce() -> Result<u8>) -> Result<()> {
        let _ = self.cmd(mfid, sfid, arg)?;
        std::thread::sleep(std::time::Duration::from_millis(150));
        let got = check()?;
        if got != arg {
            bail!("{mfid:#04x}/{sfid:#04x} write did not stick (expected {arg}, readback {got})");
        }
        Ok(())
    }

    /// SWLS (0x03/0x02): set Windows-key lock (0/1), verified by GWLS readback.
    pub fn set_win_lock(&self, on: bool) -> Result<()> {
        let v = on as u8;
        self.set_and_verify(0x03, 0x02, v, || self.win_lock())
    }
    /// GFLS (0x03/0x03): Fn-key lock state.
    pub fn fn_lock(&self) -> Result<u8> { self.byte1(0x03, 0x03, 0) }
    /// SFLS (0x03/0x04): set Fn-key lock (0/1), verified by GFLS readback.
    pub fn set_fn_lock(&self, on: bool) -> Result<()> {
        let v = on as u8;
        self.set_and_verify(0x03, 0x04, v, || self.fn_lock())
    }
    /// GCLS (0x03/0x05): Copilot-key lock state.
    pub fn copilot_lock(&self) -> Result<u8> { self.byte1(0x03, 0x05, 0) }
    /// SCLS (0x03/0x06): set Copilot-key lock (0/1), verified by GCLS readback.
    pub fn set_copilot_lock(&self, on: bool) -> Result<()> {
        let v = on as u8;
        self.set_and_verify(0x03, 0x06, v, || self.copilot_lock())
    }
    /// GTPS (0x03/0x07): turbo state.
    pub fn turbo_state(&self) -> Result<u8> { self.byte1(0x03, 0x07, 0) }
    /// STPS (0x03/0x08): set turbo state (0/1), verified by GTPS readback.
    pub fn set_turbo_state(&self, on: bool) -> Result<()> {
        let v = on as u8;
        self.set_and_verify(0x03, 0x08, v, || self.turbo_state())
    }
    /// GPFM (0x03/0x09): firmware performance mode (FTVL).
    pub fn perf_mode_code(&self) -> Result<u8> { self.byte1(0x03, 0x09, 0) }
    /// SPFM (0x03/0x0A): set firmware performance mode.
    /// The reply's byte 0 is not a status on this firmware: it carries the ECMD
    /// command used (0x94 for profile 1, 0x95 for profile 2), so success is
    /// confirmed by reading the mode back.
    pub fn set_perf_mode(&self, mode: u8) -> Result<()> {
        if mode != 1 && mode != 2 {
            bail!("unsupported perf mode {mode} (only 1 or 2 are firmware-documented)");
        }
        let _ = self.cmd(0x03, 0x0A, mode)?;
        std::thread::sleep(std::time::Duration::from_millis(300));
        let now = self.perf_mode_code()?;
        if now != mode {
            bail!("SPFM {mode:#04x} did not stick (readback {now:#04x})");
        }
        Ok(())
    }
    /// GKBT (0x03/0x0B): keyboard state word (KBST).
    pub fn kbst(&self) -> Result<u16> { self.word1(0x03, 0x0B, 0) }
    /// SKBT (0x03/0x0C): write keyboard state word.
    pub fn set_kbst(&self, v: u16) -> Result<()> {
        let mut req = [0u8; INPUT_LEN];
        req[0] = 0x03;
        req[1] = 0x0C;
        req[2] = (v & 0xFF) as u8;
        req[3] = (v >> 8) as u8;
        let r = self.call(&req)?;
        if r.status != 0 {
            bail!("SKBT failed: status={:#04x}", r.status);
        }
        Ok(())
    }

    /// Read-only: platform function "get performance mode" (MAFD=3, SUFD=9).
    pub fn performance_mode(&self) -> Result<u8> {
        self.perf_mode_code()
    }
}

/// Query the active display mode through WMI (`root\cimv2 Win32_VideoController`).
///
/// Needed by the daemon: `EnumDisplaySettings` inside a session-0 service only
/// ever reports the 1024x768 default, while this returns the real desktop mode.
pub fn video_controller_display() -> Option<(u32, u32, u32)> {
    unsafe {
        let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
        if hr.is_err() && hr.0 != 0x8001_0106u32 as i32 {
            return None;
        }
        let locator: IWbemLocator =
            CoCreateInstance(&WbemLocator, None, CLSCTX_INPROC_SERVER).ok()?;
        let ns = BSTR::from("ROOT\\CIMV2");
        let empty = BSTR::new();
        let services = locator
            .ConnectServer(&ns, &empty, &empty, &empty, 0, &empty, None::<&IWbemContext>)
            .ok()?;
        let _ = CoSetProxyBlanket(
            &services,
            RPC_C_AUTHN_WINNT,
            RPC_C_AUTHZ_NONE,
            PCWSTR::null(),
            RPC_C_AUTHN_LEVEL_CALL,
            RPC_C_IMP_LEVEL_IMPERSONATE,
            None,
            EOAC_NONE,
        );
        let query = BSTR::from(
            "SELECT CurrentHorizontalResolution, CurrentVerticalResolution, CurrentRefreshRate \
             FROM Win32_VideoController",
        );
        let wql = BSTR::from("WQL");
        let en = services
            .ExecQuery(
                &wql,
                &query,
                WBEM_FLAG_FORWARD_ONLY | WBEM_FLAG_RETURN_IMMEDIATELY,
                None::<&IWbemContext>,
            )
            .ok()?;
        loop {
            let mut objs: [Option<IWbemClassObject>; 1] = [None];
            let mut returned = 0u32;
            if en.Next(WBEM_INFINITE, &mut objs, &mut returned).is_err() || returned == 0 {
                break;
            }
            let Some(obj) = objs[0].take() else { continue };
            let w = prop_u32(&obj, "CurrentHorizontalResolution").unwrap_or(0);
            let h = prop_u32(&obj, "CurrentVerticalResolution").unwrap_or(0);
            let hz = prop_u32(&obj, "CurrentRefreshRate").unwrap_or(0);
            if w > 0 && h > 0 {
                return Some((w, h, hz));
            }
        }
        None
    }
}

unsafe fn prop_u32(obj: &IWbemClassObject, name: &str) -> Option<u32> {
    let mut var = VARIANT::default();
    let n = wide(name);
    obj.Get(pcw(&n), 0, &mut var, None, None).ok()?;
    let v = variant_u32(&var);
    if v == 0 {
        None
    } else {
        Some(v)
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


