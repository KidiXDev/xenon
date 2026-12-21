use serde_json::Value;
use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};

#[test]
fn sidecar_relays_commands() {
    let host = std::path::Path::new(env!("CARGO_BIN_EXE_xenon-host"));
    let library = host.with_file_name(if cfg!(windows) {
        "libxe54.dll"
    } else {
        "liblibxe54.so"
    });
    assert!(
        library.exists(),
        "{} is missing; run `cargo build` before `cargo test`",
        library.display()
    );
    let state_dir = std::env::temp_dir().join(format!("xenon-sidecar-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&state_dir);
    let mut child = Command::new(host)
        .arg("--state-dir")
        .arg(&state_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut ask = |request: &str| -> Value {
        writeln!(stdin, "{request}").unwrap();
        loop {
            let line = lines.next().expect("sidecar output").unwrap();
            let value: Value = serde_json::from_str(&line).unwrap();
            assert_ne!(value["event"], "fatal", "{value}");
            if value.get("event").is_none() {
                return value;
            }
        }
    };

    let info = ask(r#"{"id":1,"cmd":"info"}"#);
    assert_eq!(info["id"], 1);
    assert_eq!(info["info"]["state"], "idle");
    assert_eq!(info["info"]["fingerprint"].as_str().unwrap().len(), 64);

    let pairing = ask(r#"{"id":"p","cmd":"startPairing","ttlSecs":30}"#);
    assert_eq!(pairing["id"], "p");
    assert_eq!(pairing["pin"].as_str().unwrap().len(), 6);

    let devices = ask(r#"{"id":2,"cmd":"listDevices"}"#);
    assert_eq!(devices["devices"], serde_json::json!([]));
    assert_eq!(ask("not json")["ok"], false);
    assert_eq!(ask(r#"{"id":3,"cmd":"exit"}"#)["ok"], true);
    assert!(child.wait().unwrap().success());
    assert!(state_dir.join("identity.json").exists());
    std::fs::remove_dir_all(state_dir).unwrap();
}

#[test]
fn sidecar_relays_app_requests_and_replies() {
    use libxe54::client::{ConnectOptions, Session};
    use libxe54::protocol::{self, ClientMessage, ServerMessage};
    use std::time::Duration;

    let host = std::path::Path::new(env!("CARGO_BIN_EXE_xenon-host"));
    let state_dir = std::env::temp_dir().join(format!("xenon-sidecar-app-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&state_dir);
    let mut child = Command::new(host)
        .arg("--state-dir")
        .arg(&state_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut next = |want: &dyn Fn(&Value) -> bool| -> Value {
        loop {
            let value: Value = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
            assert_ne!(value["event"], "fatal", "{value}");
            if want(&value) {
                return value;
            }
        }
    };
    let reply_to = |id: &'static str| move |value: &Value| value["id"] == id;

    writeln!(
        stdin,
        r#"{{"id":"l","cmd":"listen","config":{{"bind":"127.0.0.1","port":0,"discovery":false}}}}"#
    )
    .unwrap();
    let listen = next(&reply_to("l"));
    assert_eq!(listen["info"]["state"], "listening", "{listen}");
    let port = listen["info"]["port"].as_u64().unwrap() as u16;
    writeln!(stdin, r#"{{"id":"p","cmd":"startPairing"}}"#).unwrap();
    let pin = next(&reply_to("p"))["pin"].as_str().unwrap().to_string();

    let identity = libxe54::store::Identity::generate("phone").unwrap();
    let mut session = Session::connect(
        ConnectOptions {
            address: ([127, 0, 0, 1], port).into(),
            identity: &identity,
            pinned_engine: None,
            device_name: "Sidecar phone".into(),
            screen: (2400, 1080),
            timeout: Duration::from_secs(5),
            version: protocol::PROTOCOL_VERSION,
            features: u32::MAX,
        },
        move |_| Some(pin),
    )
    .unwrap();
    session
        .send(&ClientMessage::AppRequest {
            id: 42,
            body: br#"{"method":"session.current"}"#.to_vec(),
        })
        .unwrap();
    let request = next(&|value| value["event"] == "app");
    assert_eq!(request["request"], 42);
    assert_eq!(request["body"]["method"], "session.current");
    assert_eq!(request["client"].as_str().unwrap().len(), 64);

    writeln!(
        stdin,
        r#"{{"id":"r","cmd":"appReply","request":42,"body":{{"running":[]}}}}"#
    )
    .unwrap();
    assert_eq!(next(&reply_to("r"))["delivered"], true);
    writeln!(
        stdin,
        r#"{{"id":"late","cmd":"appReply","request":42,"body":{{}}}}"#
    )
    .unwrap();
    assert_eq!(
        next(&reply_to("late"))["delivered"],
        false,
        "late replies are dropped"
    );
    loop {
        if let ServerMessage::AppReply { id, more, chunk } = session.receive().unwrap() {
            assert_eq!((id, more), (42, false));
            assert_eq!(
                serde_json::from_slice::<Value>(&chunk).unwrap()["running"],
                serde_json::json!([])
            );
            break;
        }
    }
    writeln!(stdin, r#"{{"id":"x","cmd":"exit"}}"#).unwrap();
    drop(session);
    assert!(child.wait().unwrap().success());
    let _ = std::fs::remove_dir_all(state_dir);
}
