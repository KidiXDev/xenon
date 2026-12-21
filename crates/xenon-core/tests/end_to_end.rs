use libxe54::client::{ClientError, ConnectOptions, Session};
use libxe54::config::StreamConfig;
use libxe54::engine::{Backend, Engine, EngineOptions, EngineState, Pipeline, Target};
use libxe54::hub::{Hub, VideoFormat};
use libxe54::input::{InputEvent, InputFactory, InputSink};
use libxe54::pairing::MAX_FAILURES;
use libxe54::protocol::{
    self, ClientMessage, MouseButton, PointerAction, RejectReason, ServerMessage,
};
use libxe54::store::Identity;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const IDR: &[u8] = &[
    0, 0, 0, 1, 0x67, 1, 0, 0, 0, 1, 0x68, 2, 0, 0, 0, 1, 0x65, 3,
];
const P: &[u8] = &[0, 0, 0, 1, 0x41, 5];

#[derive(Clone, Default)]
struct FakeBackend {
    events: Arc<Mutex<Vec<InputEvent>>>,
}

struct FakePipeline {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Pipeline for FakePipeline {
    fn failure(&self) -> Option<String> {
        None
    }
    fn encoder(&self) -> String {
        "fake".into()
    }
    fn stop(mut self: Box<Self>) {
        self.stop.store(true, Ordering::Release);
        self.thread.take().unwrap().join().unwrap();
    }
}

struct Recorder(Arc<Mutex<Vec<InputEvent>>>);

impl InputSink for Recorder {
    fn inject(&mut self, event: InputEvent) {
        self.0.lock().unwrap().push(event);
    }
}

impl Backend for FakeBackend {
    fn start(
        &self,
        _target: Target,
        config: &StreamConfig,
        hub: Arc<Hub>,
    ) -> Result<Box<dyn Pipeline>, String> {
        hub.set_video_format(VideoFormat {
            width: 1280,
            height: 720,
            fps: config.fps,
        });
        hub.set_audio_format(48_000, 2);
        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let stop = stop.clone();
            std::thread::spawn(move || {
                let mut pts = 0;
                while !stop.load(Ordering::Acquire) {
                    let frame = if hub.take_keyframe_request() { IDR } else { P };
                    hub.publish_video(pts, frame.to_vec());
                    pts += 16_000;
                    std::thread::sleep(Duration::from_millis(16));
                }
            })
        };
        Ok(Box::new(FakePipeline {
            stop,
            thread: Some(thread),
        }))
    }

    fn input_factory(&self, _target: Target, _config: &StreamConfig) -> InputFactory {
        let events = self.events.clone();
        Box::new(move || Box::new(Recorder(events.clone())))
    }
}

fn wait_until(mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !condition() {
        assert!(Instant::now() < deadline, "timed out");
        std::thread::sleep(Duration::from_millis(10));
    }
}

struct Phone {
    identity: Identity,
    pinned: Option<String>,
}

impl Phone {
    fn new() -> Self {
        Self {
            identity: Identity::generate("phone").unwrap(),
            pinned: None,
        }
    }

    fn connect(&self, address: SocketAddr, pin: Option<&str>) -> Result<Session, ClientError> {
        let pin = pin.map(str::to_string);
        Session::connect(
            ConnectOptions {
                address,
                identity: &self.identity,
                pinned_engine: self.pinned.clone(),
                device_name: "Test phone".into(),
                screen: (2400, 1080),
                timeout: Duration::from_secs(5),
            },
            move |_| pin,
        )
    }
}

fn rejected(result: Result<Session, ClientError>) -> RejectReason {
    match result {
        Err(ClientError::Rejected(reason, _)) => reason,
        Err(other) => panic!("expected a reject, got {other:?}"),
        Ok(_) => panic!("expected a reject, got a session"),
    }
}

fn start_engine(
    backend: FakeBackend,
    state_dir: Option<std::path::PathBuf>,
) -> (Engine, SocketAddr) {
    let mut engine = Engine::with_backend(Arc::new(backend), EngineOptions { state_dir }).unwrap();
    engine
        .start(
            Target::Hwnd(0x1234),
            Some(r#"{"bind":"127.0.0.1","port":0,"discovery":false}"#),
        )
        .unwrap();
    let port = engine.info()["port"].as_u64().unwrap() as u16;
    (engine, SocketAddr::from(([127, 0, 0, 1], port)))
}

#[test]
fn system_key_combos_need_opt_in() {
    let backend = FakeBackend::default();
    let events = backend.events.clone();
    let mut engine = Engine::with_backend(Arc::new(backend), EngineOptions::default()).unwrap();
    engine
        .start(
            Target::Monitor(0),
            Some(r#"{"bind":"127.0.0.1","port":0,"discovery":false,"allowSystemKeys":true}"#),
        )
        .unwrap();
    let port = engine.info()["port"].as_u64().unwrap() as u16;
    let pin = engine.start_pairing(None);
    let mut session = Phone::new()
        .connect(SocketAddr::from(([127, 0, 0, 1], port)), Some(&pin))
        .unwrap();
    session
        .send(&ClientMessage::KeyCombo {
            keys: vec![0x12, 0x09],
        })
        .unwrap();
    session
        .send(&ClientMessage::Ping { client_time: 1 })
        .unwrap();
    while !matches!(session.receive().unwrap(), ServerMessage::Pong { .. }) {}
    let key = |vk, down| InputEvent::Key { vk, down };
    assert_eq!(
        *events.lock().unwrap(),
        [
            key(0x12, true),
            key(0x09, true),
            key(0x09, false),
            key(0x12, false)
        ]
    );
}

#[test]
fn pairs_with_pin_streams_and_resumes() {
    let backend = FakeBackend::default();
    let events = backend.events.clone();
    let (mut engine, address) = start_engine(backend, None);
    let mut phone = Phone::new();

    // Unpaired device and no PIN on screen: turned away.
    assert_eq!(
        rejected(phone.connect(address, Some("000000"))),
        RejectReason::NotPaired
    );

    let pin = engine.start_pairing(None);
    let wrong = if pin == "000000" { "111111" } else { "000000" };
    assert_eq!(
        rejected(phone.connect(address, Some(wrong))),
        RejectReason::PairingFailed
    );

    let mut session = phone.connect(address, Some(&pin)).expect("pairing works");
    assert_eq!(session.engine_fingerprint, engine.fingerprint());
    assert_eq!(engine.devices().len(), 1);
    assert_eq!(
        engine.info()["pairing"]["active"],
        false,
        "PIN is single use"
    );
    phone.pinned = Some(session.engine_fingerprint.clone());

    assert_eq!(
        session.receive().unwrap(),
        ServerMessage::VideoFormat {
            width: 1280,
            height: 720,
            fps: 60
        }
    );
    assert!(matches!(
        session.receive().unwrap(),
        ServerMessage::AudioFormat { .. }
    ));
    match session.receive().unwrap() {
        ServerMessage::VideoFrame { flags, data, .. } => {
            assert_eq!(flags & protocol::VIDEO_FLAG_KEYFRAME, 1);
            assert_eq!(data, IDR);
        }
        other => panic!("expected video, got {other:?}"),
    }
    wait_until(|| engine.state() == EngineState::Streaming);

    // A second paired-or-not device is told the stream is busy.
    assert_eq!(
        rejected(Phone::new().connect(address, None)),
        RejectReason::Busy
    );

    for message in [
        ClientMessage::Pointer {
            action: PointerAction::Down,
            button: MouseButton::Left,
            x: 0.5,
            y: 0.25,
        },
        ClientMessage::Pointer {
            action: PointerAction::Up,
            button: MouseButton::Left,
            x: 0.5,
            y: 0.25,
        },
        ClientMessage::Key {
            vk: 0x5B,
            down: true,
        }, // Windows key: blocked
        ClientMessage::KeyCombo {
            keys: vec![0x12, 0x09],
        },
        ClientMessage::Key {
            vk: 0x11,
            down: true,
        }, // Ctrl held when we drop
        ClientMessage::Ping { client_time: 77 },
    ] {
        session.send(&message).unwrap();
    }
    let pong = loop {
        if let ServerMessage::Pong { client_time, .. } = session.receive().unwrap() {
            break client_time;
        }
    };
    assert_eq!(pong, 77);
    drop(session);

    wait_until(|| engine.state() == EngineState::Waiting);
    wait_until(|| events.lock().unwrap().len() == 4);
    let recorded = events.lock().unwrap().clone();
    assert_eq!(
        recorded[2],
        InputEvent::Key {
            vk: 0x11,
            down: true
        }
    );
    assert_eq!(
        recorded[3],
        InputEvent::Key {
            vk: 0x11,
            down: false
        }
    );

    // Paired device comes back without a PIN and gets a keyframe.
    let mut session = phone.connect(address, None).expect("resume works");
    let flags = loop {
        if let ServerMessage::VideoFrame { flags, .. } = session.receive().unwrap() {
            break flags;
        }
    };
    assert_eq!(flags & protocol::VIDEO_FLAG_KEYFRAME, 1);

    engine.stop();
    let bye = loop {
        match session.receive() {
            Ok(ServerMessage::Bye { reason }) => break Some(reason),
            Ok(_) => continue,
            Err(_) => break None,
        }
    };
    assert_eq!(bye.as_deref(), Some("stream stopped"));
}

#[test]
fn wrong_pins_close_the_window_and_pins_protect_the_client() {
    let (mut engine, address) = start_engine(FakeBackend::default(), None);
    let attacker = Phone::new();
    let pin = engine.start_pairing(None);
    let wrong = if pin == "000000" { "111111" } else { "000000" };
    for attempt in 1..=MAX_FAILURES {
        let reason = rejected(attacker.connect(address, Some(wrong)));
        let expected = if attempt < MAX_FAILURES {
            RejectReason::PairingFailed
        } else {
            RejectReason::PairingClosed
        };
        assert_eq!(reason, expected, "attempt {attempt}");
    }
    // Even the right PIN is useless now.
    assert_eq!(
        rejected(attacker.connect(address, Some(&pin))),
        RejectReason::NotPaired
    );

    // A client that pinned another engine refuses this one at the TLS level.
    let mut misled = Phone::new();
    misled.pinned = Some("00".repeat(32));
    assert!(matches!(
        misled.connect(address, None),
        Err(ClientError::Io(_))
    ));

    // Forgetting a device revokes it.
    let mut phone = Phone::new();
    let pin = engine.start_pairing(None);
    let session = phone.connect(address, Some(&pin)).unwrap();
    phone.pinned = Some(session.engine_fingerprint.clone());
    drop(session);
    wait_until(|| engine.state() == EngineState::Waiting);
    let fingerprint = engine.devices()[0].fingerprint.clone();
    assert!(engine.forget_device(&fingerprint));
    assert_eq!(
        rejected(phone.connect(address, None)),
        RejectReason::NotPaired
    );
}

#[test]
fn pairing_survives_restart_with_state_dir() {
    let dir = std::env::temp_dir().join(format!("xenon-e2e-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut phone = Phone::new();
    let fingerprint = {
        let (mut engine, address) = start_engine(FakeBackend::default(), Some(dir.clone()));
        let pin = engine.start_pairing(None);
        let session = phone.connect(address, Some(&pin)).unwrap();
        session.engine_fingerprint.clone()
    };
    phone.pinned = Some(fingerprint.clone());
    let (engine, address) = start_engine(FakeBackend::default(), Some(dir.clone()));
    assert_eq!(
        engine.fingerprint(),
        fingerprint,
        "same identity after restart"
    );
    assert!(
        phone.connect(address, None).is_ok(),
        "still paired after restart"
    );
    drop(engine);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn port_in_use_is_reported() {
    let blocker = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = blocker.local_addr().unwrap().port();
    let mut engine =
        Engine::with_backend(Arc::new(FakeBackend::default()), EngineOptions::default()).unwrap();
    let config = format!(r#"{{"bind":"127.0.0.1","port":{port},"discovery":false}}"#);
    let error = engine.start(Target::Hwnd(1), Some(&config)).unwrap_err();
    assert!(error.contains("could not listen"), "{error}");
    assert_eq!(engine.state(), EngineState::Idle);
}
