#![cfg(windows)]

use libxe54::client::{ConnectOptions, Session};
use libxe54::engine::{Engine, EngineOptions, Target};
use libxe54::protocol::{self, ClientMessage, ServerMessage, StreamSettings};
use libxe54::store::Identity;
use std::io::Write;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};

static LINES: Mutex<Vec<String>> = Mutex::new(Vec::new());

struct Capture;

impl log::Log for Capture {
    fn enabled(&self, metadata: &log::Metadata) -> bool {
        metadata.level() <= log::Level::Info
    }
    fn log(&self, record: &log::Record) {
        if self.enabled(record.metadata()) {
            let line = format!("{} {}", record.level(), record.args());
            println!("{line}");
            LINES.lock().unwrap().push(line);
        }
    }
    fn flush(&self) {}
}

fn logged(text: &str) -> bool {
    LINES.lock().unwrap().iter().any(|line| line.contains(text))
}

struct Recording {
    session: Session,
    format: (u16, u16, u8),
}

impl Recording {
    /// Collects video until `duration` passes and at least one keyframe at the current format arrived.
    fn record(&mut self, duration: Duration, out: &PathBuf) -> usize {
        let mut file = std::fs::File::create(out).unwrap();
        let deadline = Instant::now() + duration;
        let mut keyframes = 0;
        let mut frames = 0;
        let mut last_request = Instant::now();
        while Instant::now() < deadline || keyframes == 0 {
            if last_request.elapsed() > Duration::from_millis(250) {
                self.session.send(&ClientMessage::RequestKeyframe).unwrap();
                last_request = Instant::now();
            }
            match self.session.receive().unwrap() {
                ServerMessage::VideoFormat { width, height, fps } => {
                    self.format = (width, height, fps);
                    keyframes = 0;
                    frames = 0;
                    file = std::fs::File::create(out).unwrap();
                }
                ServerMessage::VideoFrame { flags, data, .. } => {
                    let keyframe = flags & protocol::VIDEO_FLAG_KEYFRAME != 0;
                    if keyframe || keyframes > 0 {
                        keyframes += usize::from(keyframe);
                        frames += 1;
                        file.write_all(&data).unwrap();
                    }
                }
                _ => {}
            }
        }
        frames
    }
}

#[test]
#[ignore = "captures monitor 0 with the real GPU pipeline"]
fn scales_on_the_gpu_and_changes_bitrate_live() {
    let _ = log::set_logger(&Capture).map(|()| log::set_max_level(log::LevelFilter::Info));
    let out = std::env::var("XENON_LIVE_OUT")
        .map(PathBuf::from)
        .unwrap_or_else(|_| std::env::temp_dir().join("xenon-live"));
    std::fs::create_dir_all(&out).unwrap();

    let mut engine = Engine::new(EngineOptions::default()).unwrap();
    engine
        .start(
            Target::Monitor(0),
            Some(r#"{"bind":"127.0.0.1","port":0,"discovery":false,"audio":false}"#),
        )
        .unwrap();
    let address = SocketAddr::from((
        [127, 0, 0, 1],
        engine.info()["port"].as_u64().unwrap() as u16,
    ));
    let pin = engine.start_pairing(None);
    let identity = Identity::generate("live phone").unwrap();
    let session = Session::connect(
        ConnectOptions {
            address,
            identity: &identity,
            pinned_engine: None,
            device_name: "Live test".into(),
            screen: (2400, 1080),
            timeout: Duration::from_secs(10),
            version: protocol::PROTOCOL_VERSION,
            features: u32::MAX,
        },
        move |_| Some(pin),
    )
    .unwrap();
    let mut recording = Recording {
        session,
        format: (0, 0, 0),
    };

    let native = recording.record(Duration::from_secs(1), &out.join("native.h264"));
    let (native_width, native_height, _) = recording.format;
    println!(
        "native {native_width}x{native_height}: {native} frames, encoder {}",
        engine.info()["encoder"]
    );
    assert!(native_width > 0 && native_height > 0);

    recording
        .session
        .send(&ClientMessage::StreamSettings(StreamSettings {
            max_width: 1280,
            max_height: 720,
            fps: 30,
            bitrate_kbps: 4_000,
            adaptive: false,
        }))
        .unwrap();
    let scaled = recording.record(Duration::from_secs(2), &out.join("scaled.h264"));
    let (width, height, fps) = recording.format;
    println!("scaled {width}x{height}@{fps}: {scaled} frames");
    assert!(width <= 1280 && height <= 720, "got {width}x{height}");
    assert!(
        width == 1280 || height == 720,
        "fills the box: {width}x{height}"
    );
    assert_eq!(fps, 30);
    assert!(logged("GPU scaling"), "the GPU path is active");
    assert_eq!(engine.info()["bitrateKbps"], 4_000);

    recording
        .session
        .send(&ClientMessage::StreamSettings(StreamSettings {
            max_width: 1280,
            max_height: 720,
            fps: 30,
            bitrate_kbps: 2_000,
            adaptive: false,
        }))
        .unwrap();
    recording.record(Duration::from_secs(1), &out.join("lower.h264"));
    assert_eq!(engine.info()["bitrateKbps"], 2_000);
    println!(
        "live bitrate change {}",
        if logged("reopening the encoder") {
            "needed a reopen"
        } else {
            "applied in place"
        }
    );
    engine.detach();
    std::thread::sleep(Duration::from_secs(3));
    engine.attach(Target::Monitor(0), None).unwrap();
    recording.record(Duration::from_secs(1), &out.join("reattached.h264"));
    assert!(recording.format.0 > 0, "a new stream after detach");
    engine.stop();
    std::thread::sleep(Duration::from_secs(3));
}
