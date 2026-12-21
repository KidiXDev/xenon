use crate::engine::{Engine, Target};
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::Duration;

#[derive(Deserialize)]
#[serde(tag = "cmd", rename_all = "camelCase")]
enum Request {
    Start {
        #[serde(default)]
        hwnd: Option<i64>,
        #[serde(default)]
        monitor: Option<u32>,
        #[serde(default)]
        config: Option<Value>,
    },
    Stop,
    Info,
    StartPairing {
        #[serde(default, rename = "ttlSecs")]
        ttl_secs: Option<u64>,
    },
    StopPairing,
    ListDevices,
    ForgetDevice {
        fingerprint: String,
    },
    ForgetAllDevices,
}

fn ok(mut extra: Value) -> Value {
    if let Some(object) = extra.as_object_mut() {
        object.insert("ok".into(), Value::Bool(true));
    }
    extra
}

fn error(message: impl Into<String>) -> Value {
    json!({ "ok": false, "error": message.into() })
}

pub fn handle(engine: &mut Engine, request: &str) -> Value {
    let request: Request = match serde_json::from_str(request) {
        Ok(request) => request,
        Err(parse) => return error(format!("bad request: {parse}")),
    };
    match request {
        Request::Start {
            hwnd,
            monitor,
            config,
        } => {
            let target = match (hwnd, monitor) {
                (Some(hwnd), None) => Target::Hwnd(hwnd as isize),
                (None, Some(monitor)) => Target::Monitor(monitor),
                _ => return error("start needs either hwnd or monitor"),
            };
            let config = config.map(|config| config.to_string());
            match engine.start(target, config.as_deref()) {
                Ok(()) => ok(json!({ "info": engine.info() })),
                Err(message) => error(message),
            }
        }
        Request::Stop => {
            engine.stop();
            ok(json!({ "info": engine.info() }))
        }
        Request::Info => ok(json!({ "info": engine.info() })),
        Request::StartPairing { ttl_secs } => {
            let pin = engine.start_pairing(ttl_secs.map(Duration::from_secs));
            let seconds_left = engine.info()["pairing"]["secondsLeft"].clone();
            ok(json!({ "pin": pin, "secondsLeft": seconds_left }))
        }
        Request::StopPairing => {
            engine.stop_pairing();
            ok(json!({}))
        }
        Request::ListDevices => ok(json!({ "devices": engine.devices() })),
        Request::ForgetDevice { fingerprint } => {
            ok(json!({ "removed": engine.forget_device(&fingerprint) }))
        }
        Request::ForgetAllDevices => {
            engine.forget_all_devices();
            ok(json!({}))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{EngineOptions, UnsupportedBackend};
    use std::sync::Arc;

    fn engine() -> Engine {
        Engine::with_backend(Arc::new(UnsupportedBackend), EngineOptions::default()).unwrap()
    }

    #[test]
    fn handles_commands() {
        let mut engine = engine();
        let info = handle(&mut engine, r#"{"cmd":"info","id":7}"#);
        assert_eq!(info["ok"], true);
        assert_eq!(info["info"]["state"], "idle");
        assert_eq!(info["info"]["pairing"]["active"], false);

        let pairing = handle(&mut engine, r#"{"cmd":"startPairing","ttlSecs":60}"#);
        assert_eq!(pairing["pin"].as_str().unwrap().len(), 6);
        assert_eq!(
            handle(&mut engine, r#"{"cmd":"info"}"#)["info"]["pairing"]["active"],
            true
        );
        handle(&mut engine, r#"{"cmd":"stopPairing"}"#);
        assert_eq!(
            handle(&mut engine, r#"{"cmd":"info"}"#)["info"]["pairing"]["active"],
            false
        );

        let start = handle(&mut engine, r#"{"cmd":"start","hwnd":1}"#);
        assert_eq!(start["ok"], false);
        let monitor = handle(&mut engine, r#"{"cmd":"start","monitor":0}"#);
        assert!(monitor["error"].as_str().unwrap().contains("capture"));
        for ambiguous in [
            r#"{"cmd":"start"}"#,
            r#"{"cmd":"start","hwnd":1,"monitor":0}"#,
        ] {
            assert_eq!(
                handle(&mut engine, ambiguous)["error"],
                "start needs either hwnd or monitor"
            );
        }
        assert_eq!(
            handle(&mut engine, r#"{"cmd":"listDevices"}"#)["devices"],
            json!([])
        );
        assert_eq!(
            handle(&mut engine, r#"{"cmd":"forgetDevice","fingerprint":"x"}"#)["removed"],
            false
        );
        assert_eq!(handle(&mut engine, r#"{"cmd":"nope"}"#)["ok"], false);
        assert_eq!(handle(&mut engine, "not json")["ok"], false);
    }
}
