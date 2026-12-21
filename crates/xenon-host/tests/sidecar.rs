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
