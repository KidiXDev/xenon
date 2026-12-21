mod core;

use serde_json::{Value, json};
use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const STATE_POLL: Duration = Duration::from_millis(250);
const APP_POLL: Duration = Duration::from_millis(10);

fn emit(out: &Mutex<std::io::Stdout>, value: &Value) {
    let mut out = out.lock().unwrap_or_else(|poison| poison.into_inner());
    let _ = writeln!(out, "{value}");
    let _ = out.flush();
}

fn parse_args() -> Result<Option<PathBuf>, String> {
    let mut args = std::env::args_os().skip(1);
    let mut state_dir = None;
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--state-dir") => {
                state_dir = Some(PathBuf::from(
                    args.next().ok_or("--state-dir needs a folder")?,
                ));
            }
            Some("--version") => {
                println!("xenon-host {}", env!("CARGO_PKG_VERSION"));
                std::process::exit(0);
            }
            _ => return Err(format!("unknown argument {}", arg.to_string_lossy())),
        }
    }
    Ok(state_dir)
}

fn summary(info: &Value) -> Value {
    json!([
        info["state"],
        info["client"]["fingerprint"],
        info["pairing"]["active"],
        info["failure"]
    ])
}

fn run() -> Result<(), String> {
    let state_dir = parse_args()?;
    core::harden_dll_search();
    let library = core::Core::load()?;
    let options = json!({ "stateDir": state_dir }).to_string();
    let engine = Arc::new(library.create(&options)?);
    let out = Arc::new(Mutex::new(std::io::stdout()));
    let done = Arc::new(AtomicBool::new(false));

    let connected = Arc::new(AtomicBool::new(false));
    let relay = {
        let (engine, out, done, connected) =
            (engine.clone(), out.clone(), done.clone(), connected.clone());
        std::thread::spawn(move || {
            while !done.load(Ordering::Acquire) {
                std::thread::sleep(if connected.load(Ordering::Acquire) {
                    APP_POLL
                } else {
                    STATE_POLL
                });
                let response = engine.call(r#"{"cmd":"takeAppRequests"}"#);
                for request in response["requests"].as_array().into_iter().flatten() {
                    emit(
                        &out,
                        &json!({
                            "event": "app",
                            "request": request["id"],
                            "client": request["client"],
                            "body": request["body"],
                        }),
                    );
                }
            }
        })
    };

    let watcher = {
        let (engine, out, done, connected) =
            (engine.clone(), out.clone(), done.clone(), connected.clone());
        std::thread::spawn(move || {
            let mut last = None;
            while !done.load(Ordering::Acquire) {
                std::thread::sleep(STATE_POLL);
                let response = engine.call(r#"{"cmd":"info"}"#);
                let info = &response["info"];
                connected.store(!info["client"].is_null(), Ordering::Release);
                let current = summary(info);
                if last.as_ref() != Some(&current) {
                    if last.is_some() {
                        emit(&out, &json!({ "event": "state", "info": info }));
                    }
                    last = Some(current);
                }
            }
        })
    };

    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let request: Value = match serde_json::from_str(&line) {
            Ok(request) => request,
            Err(error) => {
                emit(
                    &out,
                    &json!({ "ok": false, "error": format!("bad request: {error}") }),
                );
                continue;
            }
        };
        let id = request.get("id").cloned().unwrap_or(Value::Null);
        if request["cmd"] == "exit" {
            emit(&out, &json!({ "id": id, "ok": true }));
            break;
        }
        let mut response = engine.call(&line);
        if let Some(object) = response.as_object_mut() {
            object.insert("id".into(), id);
        }
        emit(&out, &response);
    }

    done.store(true, Ordering::Release);
    let _ = watcher.join();
    let _ = relay.join();
    engine.call(r#"{"cmd":"stop"}"#);
    Ok(())
}

fn main() {
    if let Err(error) = run() {
        println!("{}", json!({ "event": "fatal", "error": error }));
        std::process::exit(1);
    }
}
