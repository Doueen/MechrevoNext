//! mmctl: command line probe for the MECHREVO / Uniwill hardware interface.
//!
//! Read-only by design for now: it only issues OemWMIfun get-requests.

use mm_core::sensors;
use mm_core::wmi::{self, OemWmi};

fn usage() {
    eprintln!("mmctl 0.1.0 (read-only probe)");
    eprintln!("usage: mmctl <command>");
    eprintln!("  env       user-mode environment (CPU/RAM/battery/display)");
    eprintln!("  fans      read fan RPM through root\\WMI OemWMIMethod.OemWMIfun (admin required)");
    eprintln!("  mode      read firmware performance mode (admin required)");
    eprintln!("  status    env + fans + mode");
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
        _ => {
            usage();
        }
    }
}
