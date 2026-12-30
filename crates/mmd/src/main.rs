//! mmd: background service (SYSTEM) that owns the WMAA/ACPI-WMI session and
//! serves a local HTTP-less JSON-lines endpoint on 127.0.0.1:47321.
//!
//! Usage:
//!   mmd install     install the Windows service (elevated)
//!   mmd uninstall   remove it (elevated)
//!   mmd run         run the service loop in the console (elevated, for testing)
//!   mmd             SCM entry point (used by the service control manager)

#[cfg(windows)]
mod svc {
    use std::io::{BufRead, BufReader, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::time::Duration;

    use serde_json::{json, Value};

    use mm_core::state::SystemState;
    use mm_core::wmi::OemWmi;

    pub const SERVICE_NAME: &str = "mmd";
    pub const DISPLAY_NAME: &str = "Mechrevo Next Control Daemon";
    pub const PORT: u16 = 47321;

    fn handle_request(w: Option<&OemWmi>, req: &Value) -> Value {
        let cmd = req.get("cmd").and_then(|v| v.as_str()).unwrap_or("");
        match cmd {
            "ping" => json!({"ok": true, "pong": true}),
            "state" => {
                let st = SystemState::collect(w, 150);
                let mut v = serde_json::to_value(&st).unwrap_or(Value::Null);
                if let Value::Object(ref mut m) = v {
                    m.insert("ok".into(), Value::Bool(true));
                }
                v
            }
            "set" => {
                let target = req.get("target").and_then(|v| v.as_str()).unwrap_or("");
                let value = req.get("value").and_then(|v| v.as_u64()).unwrap_or(0) as u8;
                let Some(w) = w else {
                    return json!({"ok": false, "error": "wmi not available"});
                };
                let r = match target {
                    "perf_mode" => w.set_perf_mode(value),
                    "win_lock" => w.set_win_lock(value != 0),
                    "fn_lock" => w.set_fn_lock(value != 0),
                    "copilot_lock" => w.set_copilot_lock(value != 0),
                    "turbo" => w.set_turbo_state(value != 0),
                    _ => {
                        return json!({"ok": false, "error": format!("unknown target: {target}")});
                    }
                };
                match r {
                    Ok(()) => {
                        let st = SystemState::collect(Some(w), 120);
                        let mut v = serde_json::to_value(&st).unwrap_or(Value::Null);
                        if let Value::Object(ref mut m) = v {
                            m.insert("ok".into(), Value::Bool(true));
                        }
                        v
                    }
                    Err(e) => json!({"ok": false, "error": format!("{e:#}")}),
                }
            }
            _ => json!({"ok": false, "error": format!("unknown cmd: {cmd}")}),
        }
    }

    enum Job {
        Req {
            req: Value,
            reply: std::sync::mpsc::SyncSender<Value>,
        },
    }

    fn serve_conn(stream: TcpStream, tx: std::sync::mpsc::Sender<Job>) {
        let _ = stream.set_read_timeout(Some(Duration::from_secs(15)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(15)));
        let reader = BufReader::new(match stream.try_clone() {
            Ok(s) => s,
            Err(_) => return,
        });
        let mut out = stream;
        for line in reader.lines() {
            let Ok(line) = line else { break };
            let line = line.trim().to_string();
            if line.is_empty() {
                continue;
            }
            let req: Value = serde_json::from_str(&line).unwrap_or(Value::Null);
            let (rtx, rrx) = std::sync::mpsc::sync_channel::<Value>(1);
            if tx.send(Job::Req { req, reply: rtx }).is_err() {
                break;
            }
            let resp = match rrx.recv_timeout(Duration::from_secs(20)) {
                Ok(v) => v,
                Err(_) => json!({"ok": false, "error": "daemon worker timeout"}),
            };
            let mut buf = serde_json::to_string(&resp).unwrap_or_else(|_| "{}".into());
            buf.push('\n');
            if out.write_all(buf.as_bytes()).is_err() {
                break;
            }
            let _ = out.flush();
        }
    }

    pub fn run_loop(stop: Arc<AtomicBool>) {
        let listener = match TcpListener::bind(("127.0.0.1", PORT)) {
            Ok(l) => l,
            Err(e) => {
                eprintln!("mmd: bind 127.0.0.1:{PORT} failed: {e}");
                return;
            }
        };
        let _ = listener.set_nonblocking(true);

        // Single worker thread owns the COM/WMI session; connections are served
        // concurrently and funnel requests to it.
        let (tx, rx) = std::sync::mpsc::channel::<Job>();
        let worker = std::thread::spawn(move || {
            let wmi = OemWmi::connect().ok();
            if wmi.is_none() {
                eprintln!("mmd: OemWmi connect failed (running unprivileged?)");
            }
            while let Ok(Job::Req { req, reply }) = rx.recv() {
                let resp = handle_request(wmi.as_ref(), &req);
                let _ = reply.send(resp);
            }
        });

        while !stop.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((stream, _addr)) => {
                    let tx2 = tx.clone();
                    std::thread::spawn(move || serve_conn(stream, tx2));
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(40));
                }
                Err(_) => std::thread::sleep(Duration::from_millis(150)),
            }
        }
        drop(tx);
        let _ = worker.join();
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
        let _ = status_handle.set_service_status(ServiceStatus {
            service_type: ServiceType::OWN_PROCESS,
            current_state: ServiceState::Running,
            controls_accepted: ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN,
            exit_code: ServiceExitCode::Win32(0),
            checkpoint: 0,
            wait_hint: Duration::default(),
            process_id: None,
        });
        svc::run_loop(stop.clone());
        let _ = status_handle.set_service_status(ServiceStatus {
            service_type: ServiceType::OWN_PROCESS,
            current_state: ServiceState::Stopped,
            controls_accepted: ServiceControlAccept::empty(),
            exit_code: ServiceExitCode::Win32(0),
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
        ServiceAccess, ServiceErrorControl, ServiceInfo, ServiceStartType,
    };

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
        let s = mgr.create_service(&info, ServiceAccess::START | ServiceAccess::QUERY_STATUS)?;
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
            // console mode test harness
            let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            println!("mmd console mode on 127.0.0.1:{} (Ctrl+C to stop)", svc::PORT);
            svc::run_loop(stop);
        }
        _ => {
            if let Err(e) = windows_service_main::run_service() {
                eprintln!("service dispatch failed: {e}");
                std::process::exit(1);
            }
        }
    }
}
