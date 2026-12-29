#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::time::Duration;

use serde_json::{json, Value};

const DAEMON: &str = "127.0.0.1:47321";

fn rpc(req: Value) -> Value {
    let attempt = || -> std::io::Result<Value> {
        let mut s = TcpStream::connect(DAEMON)?;
        s.set_read_timeout(Some(Duration::from_secs(4)))?;
        s.set_write_timeout(Some(Duration::from_secs(4)))?;
        s.write_all(format!("{req}\n").as_bytes())?;
        let mut line = String::new();
        BufReader::new(s).read_line(&mut line)?;
        Ok(serde_json::from_str(&line).unwrap_or_else(
            |_| json!({"ok": false, "error": "invalid reply from daemon"}),
        ))
    };
    attempt().unwrap_or_else(|e| json!({"ok": false, "error": format!("daemon unreachable: {e}")}))
}

#[tauri::command]
fn get_state() -> Value {
    rpc(json!({"cmd": "state"}))
}

#[tauri::command]
fn set_target(target: String, value: u32) -> Value {
    rpc(json!({"cmd": "set", "target": target, "value": value}))
}

fn main() {
    tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![get_state, set_target])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
