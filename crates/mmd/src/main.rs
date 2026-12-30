//! mmd: background service (SYSTEM) that owns the WMAA/ACPI-WMI session and
//! serves a local HTTP-less JSON-lines endpoint on 127.0.0.1:47321.
//!
//! Usage:
//!   mmd install     install the Windows service (elevated)
//!   mmd uninstall   remove it (elevated)
//!   mmd run         run the service loop in the console (elevated, for testing)
//!   mmd             SCM entry point (used by the service control manager)

mod proto {
    use serde_json::{json, Value};

    /// Validate a `set` command before touching firmware. Never defaults a
    /// missing/invalid value to 0, and only allows documented mode values.
    pub fn parse_set(req: &Value) -> Result<(&'static str, u8), String> {
        let target = req
            .get("target")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "missing 'target'".to_string())?;
        let value = req
            .get("value")
            .and_then(|v| v.as_u64())
            .ok_or_else(|| "missing or non-integer 'value'".to_string())?;
        let value = u8::try_from(value).map_err(|_| format!("value out of range: {value}"))?;
        match target {
            "perf_mode" if value == 1 || value == 2 => Ok(("perf_mode", value)),
            "perf_mode" => Err(format!("perf_mode must be 1 or 2 (got {value})")),
            "win_lock" | "fn_lock" | "copilot_lock" | "turbo" if value <= 1 => {
                Ok((target_str(target), value))
            }
            "win_lock" | "fn_lock" | "copilot_lock" | "turbo" => {
                Err(format!("{target} must be 0 or 1 (got {value})"))
            }
            _ => Err(format!("unknown target: {target}")),
        }
    }

    fn target_str(t: &str) -> &'static str {
        match t {
            "win_lock" => "win_lock",
            "fn_lock" => "fn_lock",
            "copilot_lock" => "copilot_lock",
            "turbo" => "turbo",
            _ => unreachable!(),
        }
    }

    pub fn error_value(msg: impl Into<String>) -> Value {
        json!({"ok": false, "error": msg.into()})
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn set_validation_rejects_bad_values() {
            assert!(parse_set(&json!({"target":"perf_mode","value":1})).is_ok());
            assert!(parse_set(&json!({"target":"perf_mode","value":2})).is_ok());
            for bad in [
                json!({"target":"perf_mode"}),
                json!({"target":"perf_mode","value":0}),
                json!({"target":"perf_mode","value":3}),
                json!({"target":"perf_mode","value":"1"}),
                json!({"target":"perf_mode","value":256}),
                json!({"target":"fn_lock","value":2}),
                json!({"target":"turbo"}),
                json!({"target":"keyboard_light","value":1}),
                json!({}),
            ] {
                assert!(parse_set(&bad).is_err(), "should reject {bad}");
            }
        }
    }
}

#[cfg(windows)]
mod svc {
    use std::io::{BufRead, BufReader, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use serde_json::{json, Value};
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::NetworkManagement::IpHelper::{
        GetExtendedTcpTable, MIB_TCPTABLE_OWNER_PID, TCP_TABLE_OWNER_PID_CONNECTIONS,
    };
    use windows::Win32::Networking::WinSock::AF_INET;
    use windows::Win32::Security::{
        GetSidSubAuthority, GetSidSubAuthorityCount, TokenIntegrityLevel, TOKEN_MANDATORY_LABEL,
        TOKEN_QUERY,
    };
    use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
    use windows::Win32::System::Threading::{
        OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    use mm_core::sensors::CpuSampler;
    use mm_core::state::SystemState;
    use mm_core::thermal::ThermalSensor;
    use mm_core::wmi::OemWmi;

    use crate::proto;

    pub const SERVICE_NAME: &str = "mmd";
    pub const DISPLAY_NAME: &str = "Mechrevo Next Control Daemon";
    pub const PORT: u16 = 47321;

    const MAX_LINE_LEN: usize = 64 * 1024;
    const MAX_CONNECTIONS: usize = 32;

    pub fn log_error(msg: &str) {
        eprintln!("mmd: {msg}");
        let dir = std::path::Path::new(r"C:\ProgramData\MechrevoNext");
        let _ = std::fs::create_dir_all(dir);
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("mmd.log")) {
            use std::io::Write;
            let _ = writeln!(f, "{msg}");
        }
    }

    fn is_medium_or_higher_client(pid: u32) -> bool {
        unsafe {
            let mut sess = 0u32;
            if ProcessIdToSessionId(pid, &mut sess).is_err() {
                return false;
            }
            let Ok(hproc) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
                return false;
            };
            let proc_guard = HandleGuard(hproc);
            let mut htok = HANDLE::default();
            if OpenProcessToken(proc_guard.0, TOKEN_QUERY, &mut htok).is_err() {
                return false;
            }
            let tok_guard = HandleGuard(htok);
            let mut len = 0u32;
            let _ = windows::Win32::Security::GetTokenInformation(
                tok_guard.0, TokenIntegrityLevel, None, 0, &mut len,
            );
            if len == 0 {
                return false;
            }
            let mut buf = vec![0u8; len as usize];
            if windows::Win32::Security::GetTokenInformation(
                tok_guard.0,
                TokenIntegrityLevel,
                Some(buf.as_mut_ptr() as *mut _),
                len,
                &mut len,
            )
            .is_err()
            {
                return false;
            }
            let label = &*(buf.as_ptr() as *const TOKEN_MANDATORY_LABEL);
            let psid = label.Label.Sid;
            if psid.0.is_null() {
                return false;
            }
            let count = *GetSidSubAuthorityCount(psid);
            if count == 0 {
                return false;
            }
            let rid = *GetSidSubAuthority(psid, (count - 1) as u32);
            const SECURITY_MANDATORY_MEDIUM_RID_U32: u32 = 8192;
            rid >= SECURITY_MANDATORY_MEDIUM_RID_U32
        }
    }

    struct HandleGuard(HANDLE);
    impl Drop for HandleGuard {
        fn drop(&mut self) {
            let _ = unsafe { CloseHandle(self.0) };
        }
    }

    fn client_pid_for_stream(stream: &TcpStream) -> Option<u32> {
        let local = stream.local_addr().ok()?;
        let peer = stream.peer_addr().ok()?;
        unsafe {
            let mut size = 0u32;
            let rc = GetExtendedTcpTable(
                None,
                &mut size,
                false,
                AF_INET.0 as u32,
                TCP_TABLE_OWNER_PID_CONNECTIONS,
                0,
            );
            if rc != 122 || size == 0 {
                return None;
            }
            let mut buf = vec![0u8; size as usize];
            let rc = GetExtendedTcpTable(
                Some(buf.as_mut_ptr() as *mut _),
                &mut size,
                false,
                AF_INET.0 as u32,
                TCP_TABLE_OWNER_PID_CONNECTIONS,
                0,
            );
            if rc != 0 || size < std::mem::size_of::<MIB_TCPTABLE_OWNER_PID>() as u32 {
                return None;
            }
            // MIB_TCPTABLE_OWNER_PID starts with DWORD dwNumEntries followed by the array.
            let num = *(buf.as_ptr() as *const u32) as usize;
            let rows = buf.as_ptr()
                .add(std::mem::size_of::<u32>())
                as *const windows::Win32::NetworkManagement::IpHelper::MIB_TCPROW_OWNER_PID;
            for i in 0..num {
                let row = &*rows.add(i);
                let lport = u16::from_be(row.dwLocalPort as u16);
                let rport = u16::from_be(row.dwRemotePort as u16);
                if lport == local.port() && rport == peer.port() {
                    return Some(row.dwOwningPid);
                }
            }
        }
        None
    }

    /// A client may issue hardware writes only if its process token has at
    /// least Medium integrity (blocks browser sandboxes, AppContainer/UWP apps
    /// and Low-IL processes from driving the SYSTEM service). Local admin/user
    /// shells (`mmui`, `mmctl`, PowerShell) naturally qualify.
    fn is_trusted_client(stream: &TcpStream) -> bool {
        let Some(pid) = client_pid_for_stream(stream) else {
            return false;
        };
        is_medium_or_higher_client(pid)
    }

    fn handle_request(
        w: Option<&OemWmi>,
        thermal: Option<&ThermalSensor>,
        cpu: &mut CpuSampler,
        req: &Value,
        trusted_writer: bool,
    ) -> Value {
        let cmd = req.get("cmd").and_then(|v| v.as_str()).unwrap_or("");
        match cmd {
            "ping" => json!({"ok": true, "pong": true}),
            "state" => {
                let st = SystemState::collect(w, thermal, cpu);
                let mut v = serde_json::to_value(&st).unwrap_or(Value::Null);
                if let Value::Object(ref mut m) = v {
                    m.insert("ok".into(), Value::Bool(true));
                }
                v
            }
            "set" => {
                let Ok((target, value)) = proto::parse_set(req) else {
                    return proto::error_value(proto::parse_set(req).unwrap_err());
                };
                if !trusted_writer {
                    return proto::error_value("set denied: client process is not at Medium+ integrity level");
                }
                let Some(w) = w else {
                    return json!({"ok": false, "error": "wmi not available"});
                };
                let r = match target {
                    "perf_mode" => w.set_perf_mode(value),
                    "win_lock" => w.set_win_lock(value != 0),
                    "fn_lock" => w.set_fn_lock(value != 0),
                    "copilot_lock" => w.set_copilot_lock(value != 0),
                    "turbo" => w.set_turbo_state(value != 0),
                    _ => return proto::error_value(format!("unknown target: {target}")),
                };
                match r {
                    Ok(()) => {
                        let st = SystemState::collect(Some(w), thermal, cpu);
                        let mut v = serde_json::to_value(&st).unwrap_or(Value::Null);
                        if let Value::Object(ref mut m) = v {
                            m.insert("ok".into(), Value::Bool(true));
                        }
                        v
                    }
                    Err(e) => {
                        let st = SystemState::collect(Some(w), thermal, cpu);
                        let mut v = serde_json::to_value(&st).unwrap_or(Value::Null);
                        if let Value::Object(ref mut m) = v {
                            m.insert("ok".into(), Value::Bool(false));
                            m.insert("error".into(), Value::String(format!("{e:#}")));
                        }
                        v
                    }
                }
            }
            _ => proto::error_value(format!("unknown cmd: {cmd}")),
        }
    }

    enum Job {
        Req {
            req: Value,
            trusted_writer: bool,
            reply: std::sync::mpsc::SyncSender<Value>,
        },
    }

    fn read_line_bounded(reader: &mut BufReader<TcpStream>, stop: &AtomicBool) -> Option<std::io::Result<Option<String>>> {
        let mut buf = Vec::with_capacity(256);
        loop {
            if stop.load(Ordering::Relaxed) {
                return None;
            }
            match reader.fill_buf() {
                Ok(slice) => {
                    if slice.is_empty() {
                        return Some(Ok(if buf.is_empty() { None } else { String::from_utf8(buf).ok() }));
                    }
                    if let Some(pos) = slice.iter().position(|&b| b == b'\n') {
                        if buf.len() + pos > MAX_LINE_LEN {
                            reader.consume(pos + 1);
                            return Some(Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "line too long")));
                        }
                        buf.extend_from_slice(&slice[..pos]);
                        reader.consume(pos + 1);
                        return Some(String::from_utf8(buf).map(Some).map_err(|_| {
                            std::io::Error::new(std::io::ErrorKind::InvalidData, "invalid utf-8")
                        }));
                    } else {
                        if buf.len() + slice.len() > MAX_LINE_LEN {
                            return Some(Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "line too long")));
                        }
                        buf.extend_from_slice(slice);
                        let n = slice.len();
                        reader.consume(n);
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock || e.kind() == std::io::ErrorKind::TimedOut => {
                    // Re-check `stop` so idle keep-alive sockets never stall shutdown.
                    std::thread::sleep(Duration::from_millis(20));
                    continue;
                }
                Err(e) => return Some(Err(e)),
            }
        }
    }

    fn serve_conn(stream: TcpStream, tx: std::sync::mpsc::Sender<Job>, stop: Arc<AtomicBool>) {
        let mut writer_checked: Option<bool> = None;
        let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
        let Ok(reader_sock) = stream.try_clone() else { return };
        let mut reader = BufReader::new(reader_sock);
        let mut out = stream;
        loop {
            let line = match read_line_bounded(&mut reader, &stop) {
                None => break,
                Some(Ok(None)) => {
                    if stop.load(Ordering::Relaxed) { break; }
                    continue;
                }
                Some(Ok(Some(s))) => s,
                Some(Err(_)) => break,
            };
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let req: Value = match serde_json::from_str(line) {
                Ok(v) => v,
                Err(_) => {
                    let _ = out.write_all(b"{\"ok\":false,\"error\":\"invalid json\"}\n");
                    let _ = out.flush();
                    continue;
                }
            };
            let (rtx, rrx) = std::sync::mpsc::sync_channel::<Value>(1);
            let trusted_writer = if req.get("cmd").and_then(|c| c.as_str()) == Some("set") {
                *writer_checked.get_or_insert_with(|| {
                    is_trusted_client(&out)
                })
            } else {
                false
            };
            if tx.send(Job::Req { req, trusted_writer, reply: rtx }).is_err() {
                break;
            }
            let start = Instant::now();
            let resp = loop {
                match rrx.recv_timeout(Duration::from_millis(200)) {
                    Ok(v) => break v,
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                        if stop.load(Ordering::Relaxed) || start.elapsed() >= Duration::from_secs(20) {
                            break proto::error_value("daemon worker timeout");
                        }
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                        break proto::error_value("daemon worker stopped");
                    }
                }
            };
            let mut buf = serde_json::to_string(&resp).unwrap_or_else(|_| "{}".into());
            buf.push('\n');
            if out.write_all(buf.as_bytes()).is_err() {
                break;
            }
            let _ = out.flush();
        }
    }

    pub fn run_loop(stop: Arc<AtomicBool>) -> Result<(), String> {
        let listener = TcpListener::bind(("127.0.0.1", PORT))
            .map_err(|e| format!("bind 127.0.0.1:{PORT} failed: {e}"))?;
        let _ = listener.set_nonblocking(true);

        // Single worker thread owns COM/WMI; connections are served concurrently
        // and funnel requests to it. Worker checks `stop` between jobs so a dead
        // client or long WMI call cannot block shutdown indefinitely.
        let (tx, rx) = std::sync::mpsc::channel::<Job>();
        let stop_worker = stop.clone();
        let worker = std::thread::spawn(move || {
            let wmi = match OemWmi::connect() {
                Ok(w) => Some(w),
                Err(e) => {
                    eprintln!("mmd: OemWmi connect failed: {e:#}");
                    None
                }
            };
            let thermal = ThermalSensor::new().ok();
            let mut cpu = CpuSampler::new();
            let mut last_idle_sample = Instant::now() - Duration::from_secs(1);
            loop {
                while let Ok(job) = rx.try_recv() {
                    let Job::Req { req, trusted_writer, reply } = job;
                    let resp = handle_request(wmi.as_ref(), thermal.as_ref(), &mut cpu, &req, trusted_writer);
                    let _ = reply.send(resp);
                }
                if stop_worker.load(Ordering::SeqCst) {
                    break;
                }
                // Keep the delta-based CPU sampler warm even when idle.
                if last_idle_sample.elapsed() >= Duration::from_secs(1) {
                    let _ = cpu.sample();
                    last_idle_sample = Instant::now();
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        });

        let active = Arc::new(AtomicUsize::new(0));
        let mut handles = Vec::new();
        while !stop.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((stream, _addr)) => {
                    if active.load(Ordering::Relaxed) >= MAX_CONNECTIONS {
                        let mut s = stream;
                        let msg = b"{\"ok\":false,\"error\":\"too many connections\"}\n";
                        let _ = s.write_all(msg);
                        continue;
                    }
                    active.fetch_add(1, Ordering::Relaxed);
                    let tx2 = tx.clone();
                    let stop2 = stop.clone();
                    let active2 = active.clone();
                    handles.push(std::thread::spawn(move || {
                        serve_conn(stream, tx2, stop2);
                        active2.fetch_sub(1, Ordering::Relaxed);
                    }));
                    handles.retain(|h| !h.is_finished());
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(30));
                }
                Err(_) => std::thread::sleep(Duration::from_millis(100)),
            }
        }
        drop(tx);
        // Do NOT join connection threads: idle keep-alive sockets exit within
        // one 500 ms read-timeout tick on their own after `stop` is set.
        let _ = worker.join();
        Ok(())
    }
}

#[cfg(windows)]
mod windows_service_main {
    use std::ffi::OsString;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::time::Duration;

    use windows_service::service::{
        ServiceControl, ServiceControlAccept, ServiceExitCode, ServiceState, ServiceStatus,
        ServiceType,
    };
    use windows_service::service_control_handler::{self, ServiceControlHandlerResult};
    use windows_service::{define_windows_service, service_dispatcher};

    use crate::svc;

    define_windows_service!(ffi_service_main, service_main);

    fn service_main(_args: Vec<OsString>) {
        let stop = Arc::new(AtomicBool::new(false));
        let stop2 = stop.clone();
        let handler = move |control| match control {
            ServiceControl::Stop | ServiceControl::Shutdown => {
                stop2.store(true, Ordering::SeqCst);
                ServiceControlHandlerResult::NoError
            }
            ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
            _ => ServiceControlHandlerResult::NotImplemented,
        };
        let status_handle = match service_control_handler::register(svc::SERVICE_NAME, handler) {
            Ok(h) => h,
            Err(_) => return,
        };
        // Report START_PENDING during initialization so SCM does not time out
        // the service while WMI/COM warms up.
        let _ = status_handle.set_service_status(ServiceStatus {
            service_type: ServiceType::OWN_PROCESS,
            current_state: ServiceState::StartPending,
            controls_accepted: ServiceControlAccept::empty(),
            exit_code: ServiceExitCode::Win32(0),
            checkpoint: 1,
            wait_hint: Duration::from_secs(10),
            process_id: None,
        });
        let _ = status_handle.set_service_status(ServiceStatus {
            service_type: ServiceType::OWN_PROCESS,
            current_state: ServiceState::Running,
            controls_accepted: ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN,
            exit_code: ServiceExitCode::Win32(0),
            checkpoint: 0,
            wait_hint: Duration::default(),
            process_id: None,
        });
        let result = svc::run_loop(stop.clone());
        // Non-zero exit code + failure_actions_on_non_crash_failures ensures SCM
        // restarts us even on clean-process-exit failures (e.g. port bind conflict).
        let exit_code = if result.is_ok() {
            ServiceExitCode::Win32(0)
        } else {
            ServiceExitCode::ServiceSpecific(1)
        };
        if let Err(e) = &result {
            svc::log_error(&format!("service run_loop failed: {e}"));
        }
        let _ = status_handle.set_service_status(ServiceStatus {
            service_type: ServiceType::OWN_PROCESS,
            current_state: ServiceState::Stopped,
            controls_accepted: ServiceControlAccept::empty(),
            exit_code,
            checkpoint: 0,
            wait_hint: Duration::default(),
            process_id: None,
        });
    }

    pub fn run_service() -> windows_service::Result<()> {
        service_dispatcher::start(svc::SERVICE_NAME, ffi_service_main)
    }

    use windows_service::service_manager::{ServiceManager, ServiceManagerAccess};
    use windows_service::service::{
        ServiceAccess, ServiceAction, ServiceActionType, ServiceErrorControl,
        ServiceFailureActions, ServiceFailureResetPeriod, ServiceInfo, ServiceStartType,
    };

    fn configure_failure_recovery(s: &windows_service::service::Service) -> windows_service::Result<()> {
        s.update_failure_actions(ServiceFailureActions {
            reset_period: ServiceFailureResetPeriod::After(Duration::from_secs(86400)),
            reboot_msg: None,
            command: None,
            actions: Some(vec![
                ServiceAction { action_type: ServiceActionType::Restart, delay: Duration::from_secs(5) },
                ServiceAction { action_type: ServiceActionType::Restart, delay: Duration::from_secs(10) },
                ServiceAction { action_type: ServiceActionType::Restart, delay: Duration::from_secs(30) },
            ]),
        })?;
        s.set_failure_actions_on_non_crash_failures(true)
    }

    /// Install (or reinstall) the service and wait until it is Running.
    /// Safe to re-run: an existing definition is stopped and replaced so the
    /// binary path is always refreshed.
    pub fn install() -> anyhow::Result<()> {
        let mgr = ServiceManager::local_computer(
            None::<&str>,
            ServiceManagerAccess::CREATE_SERVICE | ServiceManagerAccess::CONNECT,
        )?;
        let exe = std::env::current_exe()?;

        if let Ok(old) = mgr.open_service(
            svc::SERVICE_NAME,
            ServiceAccess::STOP | ServiceAccess::DELETE | ServiceAccess::QUERY_STATUS,
        ) {
            let _ = old.stop();
            for _ in 0..50 {
                match old.query_status() {
                    Ok(st) if st.current_state == ServiceState::Stopped => break,
                    _ => std::thread::sleep(Duration::from_millis(100)),
                }
            }
            let _ = old.delete();
            drop(old);
            for _ in 0..50 {
                if mgr
                    .open_service(svc::SERVICE_NAME, ServiceAccess::QUERY_STATUS)
                    .is_err()
                {
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }

        let info = ServiceInfo {
            name: svc::SERVICE_NAME.into(),
            display_name: svc::DISPLAY_NAME.into(),
            service_type: ServiceType::OWN_PROCESS,
            start_type: ServiceStartType::AutoStart,
            error_control: ServiceErrorControl::Normal,
            executable_path: exe.clone(),
            launch_arguments: Vec::new(),
            dependencies: Vec::new(),
            account_name: None,
            account_password: None,
        };
        let s = mgr.create_service(
            &info,
            ServiceAccess::START | ServiceAccess::QUERY_STATUS | ServiceAccess::CHANGE_CONFIG,
        )?;
        configure_failure_recovery(&s)?;
        s.start(&[] as &[&str])?;
        for _ in 0..100 {
            if let Ok(st) = s.query_status() {
                if st.current_state == ServiceState::Running {
                    println!(
                        "installed {} -> {} (running)",
                        svc::SERVICE_NAME,
                        exe.display()
                    );
                    return Ok(());
                }
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        anyhow::bail!("service installed but did not reach the Running state");
    }

    pub fn uninstall() -> anyhow::Result<()> {
        let mgr = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)?;
        let s = mgr.open_service(
            svc::SERVICE_NAME,
            ServiceAccess::STOP | ServiceAccess::DELETE | ServiceAccess::QUERY_STATUS,
        )?;
        let _ = s.stop();
        for _ in 0..50 {
            match s.query_status() {
                Ok(st) if st.current_state == ServiceState::Stopped => break,
                _ => std::thread::sleep(Duration::from_millis(100)),
            }
        }
        s.delete()?;
        drop(s);
        for _ in 0..50 {
            if mgr
                .open_service(svc::SERVICE_NAME, ServiceAccess::QUERY_STATUS)
                .is_err()
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        println!("stopped and deleted {}", svc::SERVICE_NAME);
        Ok(())
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(|s| s.as_str()) {
        Some("install") => {
            if let Err(e) = windows_service_main::install() {
                eprintln!("install failed: {e:#}");
                std::process::exit(1);
            }
        }
        Some("uninstall") => {
            if let Err(e) = windows_service_main::uninstall() {
                eprintln!("uninstall failed: {e:#}");
                std::process::exit(1);
            }
        }
        Some("run") => {
            let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            println!("mmd console mode on 127.0.0.1:{} (Ctrl+C to stop)", svc::PORT);
            if let Err(e) = svc::run_loop(stop) {
                eprintln!("mmd: {e}");
                std::process::exit(1);
            }
        }
        _ => {
            if let Err(e) = windows_service_main::run_service() {
                eprintln!("service dispatch failed: {e}");
                std::process::exit(1);
            }
        }
    }
}
