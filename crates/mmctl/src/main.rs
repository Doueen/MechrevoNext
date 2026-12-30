//! mmctl: command line probe and control tool for the MECHREVO hardware interface.

use mm_core::sensors;
use mm_core::wmi::{self, OemWmi};

fn usage() {
    eprintln!("mmctl 0.1.0");
    eprintln!("usage: mmctl <command>");
    eprintln!("  env       user-mode environment (CPU/RAM/battery/display)");
    eprintln!("  fans      read fan RPM through root\\WMI OemWMIMethod.OemWMIfun (admin required)");
    eprintln!("  mode      read firmware performance mode (admin required)");
    eprintln!("  state     all WMAA read-only state (admin required)");
    eprintln!("  status    env + fans + mode");
    eprintln!("  set-mode <1|2>  set firmware performance mode, verified by readback (admin required)");
    eprintln!("  probe     run environment + generic read-only WMAA probes (admin required)");
    eprintln!("  fan <auto|quiet|balanced|performance|manual [pwm%]|custom json_points>");
    eprintln!("  battery <off|<lower_pct> [upper_pct]>  get (no arg) or set charge limit via daemon RPC (default upper=min(95, lower+15))");
    eprintln!("  kb-light [0|1|2]  get (no arg) or set keyboard backlight level via daemon RPC");
    eprintln!("  rpc '<json>'   send raw JSON to daemon RPC (e.g. '{{\"cmd\":\"state\"}}')");
    eprintln!("  wmicall <hex bytes...>  send raw 64-byte OemWMIfun probe (admin required, debug)");
}

fn daemon_rpc(req: serde_json::Value) -> Result<serde_json::Value, String> {
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpStream;
    let mut s = TcpStream::connect("127.0.0.1:47321").map_err(|e| format!("connect daemon: {e}"))?;
    s.set_read_timeout(Some(std::time::Duration::from_secs(15))).ok();
    s.set_write_timeout(Some(std::time::Duration::from_secs(15))).ok();
    s.write_all(format!("{req}\n").as_bytes()).map_err(|e| e.to_string())?;
    let mut line = String::new();
    BufReader::new(s).read_line(&mut line).map_err(|e| e.to_string())?;
    serde_json::from_str(&line).map_err(|e| format!("parse reply: {e}: {line}"))
}

fn print_env(cpu_ms: u64) {
    println!("== environment ==");
    if let Some(m) = sensors::memory() {
        println!(
            "memory : {}/{} MB ({}%)",
            m.used_mb, m.total_mb, m.load_percent
        );
    }
    if let Some(p) = sensors::power() {
        println!(
            "power  : AC={} battery={}% charging={}",
            if p.ac_online { "online" } else { "offline" },
            p.battery_percent,
            p.charging
        );
    }
    if let Some(d) = sensors::display() {
        println!(
            "display: {}x{} @{}Hz {}bpp",
            d.width, d.height, d.refresh_hz, d.bpp
        );
    }
    if let Some(cpu) = sensors::cpu_usage(cpu_ms) {
        println!("cpu    : {:.1}%", cpu);
    }
}

fn print_fans(w: &OemWmi) {
    for idx in 0u8..2 {
        match w.fan_rpm(idx) {
            Ok(rpm) => println!("fan{}   : {} RPM", idx + 1, rpm),
            Err(e) => println!("fan{}   : error: {e:#}", idx + 1),
        }
    }
}

fn print_mode(w: &OemWmi) {
    match w.performance_mode() {
        Ok(code) => println!("mode   : {code:#04x} ({code})"),
        Err(e) => println!("mode   : error: {e:#}"),
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cmd = args.first().map(String::as_str).unwrap_or("help");
    match cmd {
        "env" => print_env(300),
        "fans" => match OemWmi::connect() {
            Ok(w) => print_fans(&w),
            Err(e) => {
                println!("fan1   : error: {e:#}");
                println!("fan2   : error: {e:#}");
            }
        },
        "mode" => match OemWmi::connect() {
            Ok(w) => print_mode(&w),
            Err(e) => println!("mode   : error: {e:#}"),
        },
        "status" => {
            print_env(300);
            match OemWmi::connect() {
                Ok(w) => {
                    print_fans(&w);
                    print_mode(&w);
                }
                Err(e) => println!("wmi    : error: {e:#}"),
            }
        }
        "state" => match OemWmi::connect() {
            Ok(w) => {
                println!("== wmi state ==");
                match w.interface_version() {
                    Ok(v) => println!("wmi_ver     : {v:#010x}"),
                    Err(e) => println!("wmi_ver     : error {e:#}"),
                }
                for i in 0u8..2 {
                    match w.fan_rpm(i) {
                        Ok(v) => println!("fan{}        : {} RPM", i + 1, v),
                        Err(e) => println!("fan{}        : error {e:#}", i + 1),
                    }
                }
                for (name, r) in [
                    ("perf_mode", w.perf_mode_code()),
                    ("win_lock", w.win_lock()),
                    ("fn_lock", w.fn_lock()),
                    ("copilot_lock", w.copilot_lock()),
                    ("turbo", w.turbo_state()),
                ] {
                    match r {
                        Ok(v) => println!("{name:<12}: {v:#04x} ({v})"),
                        Err(e) => println!("{name:<12}: error {e:#}"),
                    }
                }
                match w.kbst() {
                    Ok(v) => println!("kbst        : {v:#06x}"),
                    Err(e) => println!("kbst        : error {e:#}"),
                }
            }
            Err(e) => println!("wmi    : error: {e:#}"),
        },
        "set-mode" => {
            let mode = args
                .get(1)
                .and_then(|s| s.parse::<u8>().ok())
                .unwrap_or(0);
            if mode != 1 && mode != 2 {
                eprintln!("usage: mmctl set-mode <1|2>");
                std::process::exit(2);
            }
            match OemWmi::connect() {
                Ok(w) => {
                    let before = w.perf_mode_code().unwrap_or(0);
                    println!("before: {before:#04x}");
                    match w.set_perf_mode(mode) {
                        Ok(()) => println!("set:    {mode:#04x} ok"),
                        Err(e) => {
                            println!("set:    error {e:#}");
                            std::process::exit(1);
                        }
                    }
                    std::thread::sleep(std::time::Duration::from_millis(500));
                    match w.perf_mode_code() {
                        Ok(v) => println!("after : {v:#04x}"),
                        Err(e) => {
                            println!("after : error {e:#}");
                            std::process::exit(1);
                        }
                    }
                }
                Err(e) => {
                    println!("wmi    : error: {e:#}");
                    std::process::exit(1);
                }
            }
        }
        "probe" => {
            print_env(300);
            match OemWmi::connect() {
                Ok(w) => {
                    println!("wmi    : instance {}", w.instance_name);
                    // generic read-only probes
                    for req in [
                        [2u8, 1, 0],
                        [2, 1, 1],
                        [3, 9, 0],
                    ] {
                        match w.call(&req) {
                            Ok(r) => println!(
                                "call {:?} -> status={:#04x} reserved={:#010x} out[{}]={}",
                                req,
                                r.status,
                                r.reserved,
                                r.output.len(),
                                wmi::hex(&r.output[..r.output.len().min(16)])
                            ),
                            Err(e) => println!("call {:?} -> error: {e:#}", req),
                        }
                    }
                }
                Err(e) => println!("wmi    : error: {e:#}"),
            }
        }
        "wmicall" => {
            let mut req = Vec::new();
            for s in &args[1..] {
                if let Ok(v) = u8::from_str_radix(s.trim_start_matches("0x"), 16) {
                    req.push(v);
                }
            }
            match OemWmi::connect() {
                Ok(w) => match w.call(&req) {
                    Ok(r) => {
                        let hex_out: Vec<String> = r.output.iter().map(|b| format!("{b:02X}")).collect();
                        println!("ok status={} out_len={} out=[{}] reserved={}", r.status, r.output.len(), hex_out.join(" "), r.reserved);
                    }
                    Err(e) => { println!("wmi call error: {e:#}"); std::process::exit(1); }
                },
                Err(e) => { println!("wmi connect error: {e:#}"); std::process::exit(1); }
            }
        }
        "rpc" => {
            let raw = args.get(1).map(String::as_str).unwrap_or("{\"cmd\":\"state\"}");
            match serde_json::from_str::<serde_json::Value>(raw) {
                Ok(v) => match daemon_rpc(v) {
                    Ok(r) => println!("{}", serde_json::to_string_pretty(&r).unwrap_or_default()),
                    Err(e) => { eprintln!("{e}"); std::process::exit(1); }
                },
                Err(e) => { eprintln!("invalid json: {e}"); std::process::exit(2); }
            }
        }
        "fan" => {
            let mode = args.get(1).map(String::as_str).unwrap_or("auto");
            let req = match mode {
                "manual" => {
                    let pwm = args.get(2).and_then(|s| s.parse::<u8>().ok()).unwrap_or(50);
                    serde_json::json!({"cmd":"fan_set","mode":"manual","pwm":pwm})
                }
                "custom" => {
                    let pts: serde_json::Value = args.get(2)
                        .and_then(|s| serde_json::from_str(s).ok())
                        .unwrap_or(serde_json::json!([]));
                    serde_json::json!({"cmd":"fan_set","mode":"curve","points":pts})
                }
                _ => serde_json::json!({"cmd":"fan_set","mode":mode}),
            };
            match daemon_rpc(req) {
                Ok(r) => println!("{}", serde_json::to_string_pretty(&r).unwrap_or_default()),
                Err(e) => { eprintln!("{e}"); std::process::exit(1); }
            }
        }
        "battery" => {
            let req = match args.get(1).map(String::as_str) {
                None => serde_json::json!({"cmd":"state"}),
                Some("off") => serde_json::json!({"cmd":"battery_set","enabled":false}),
                Some(s) => {
                    let lower = s.parse::<u8>().unwrap_or(0);
                    let default_upper = (lower.saturating_add(15)).min(95).max(lower);
                    let upper = args.get(2).and_then(|v| v.parse::<u8>().ok()).unwrap_or(default_upper);
                    serde_json::json!({"cmd":"battery_set","enabled":true,"lower":lower,"upper":upper})
                }
            };
            match daemon_rpc(req) {
                Ok(r) => {
                    if args.get(1).is_none() {
                        println!("battery_limit: {}", r.get("battery_limit").unwrap_or(&serde_json::Value::Null));
                    } else {
                        println!("{}", serde_json::to_string_pretty(&r).unwrap_or_default());
                    }
                }
                Err(e) => { eprintln!("{e}"); std::process::exit(1); }
            }
        }
        "kb-light" => match args.get(1).map(String::as_str) {
            None => match daemon_rpc(serde_json::json!({"cmd": "state"})) {
                Ok(v) => {
                    println!("kb_backlight     : {:?}", v.get("kb_backlight"));
                    println!("kb_backlight_ok  : {:?}", v.get("kb_backlight_ok"));
                }
                Err(e) => {
                    eprintln!("kb-light get failed: {e}");
                    std::process::exit(1);
                }
            },
            Some(s) => {
                let level: u8 = s.parse().unwrap_or(255);
                if level > 2 {
                    eprintln!("usage: mmctl kb-light [0|1|2]");
                    std::process::exit(2);
                }
                match daemon_rpc(serde_json::json!({"cmd": "kb_light_set", "level": level})) {
                    Ok(v) => {
                        println!("ok={} kb_backlight={:?} error={:?}", v["ok"], v["kb_backlight"], v["error"]);
                        if v.get("ok").and_then(|x| x.as_bool()) != Some(true) {
                            std::process::exit(1);
                        }
                    }
                    Err(e) => {
                        eprintln!("kb-light set failed: {e}");
                        std::process::exit(1);
                    }
                }
            }
        },
        _ => {
            usage();
        }
    }
}
