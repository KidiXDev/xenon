use libxe54::client::{ClientError, ConnectOptions, Session};
use libxe54::config::StreamConfig;
use libxe54::engine::{Backend, Engine, EngineOptions, EngineState, Pipeline, Target};
use libxe54::hub::{Hub, VideoFormat};
use libxe54::input::{InputEvent, InputFactory, InputSink};
use libxe54::pairing::MAX_FAILURES;
use libxe54::protocol::{
    self, ClientMessage, MouseButton, PointerAction, RejectReason, ServerMessage, StreamSettings,
    features,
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
    texts: Arc<Mutex<Vec<String>>>,
    hub: Arc<Mutex<Option<Arc<Hub>>>>,
    broken: Arc<AtomicBool>,
}

struct FakePipeline {
    stop: Arc<AtomicBool>,
    broken: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Pipeline for FakePipeline {
    fn failure(&self) -> Option<String> {
        self.broken
            .load(Ordering::Acquire)
            .then(|| "the game window was closed".into())
    }
    fn encoder(&self) -> String {
        "fake".into()
    }
    fn stop(mut self: Box<Self>) {
        self.stop.store(true, Ordering::Release);
        self.thread.take().unwrap().join().unwrap();
    }
}

struct Recorder(Arc<Mutex<Vec<InputEvent>>>, Arc<Mutex<Vec<String>>>);

impl InputSink for Recorder {
    fn inject(&mut self, event: InputEvent) {
        self.0.lock().unwrap().push(event);
    }

    fn text(&mut self, text: &str) {
        self.1.lock().unwrap().push(text.into());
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
        *self.hub.lock().unwrap() = Some(hub.clone());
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
            broken: self.broken.clone(),
            thread: Some(thread),
        }))
    }

    fn input_factory(&self, _target: Target, _config: &StreamConfig) -> InputFactory {
        let (events, texts) = (self.events.clone(), self.texts.clone());
        Box::new(move || Box::new(Recorder(events.clone(), texts.clone())))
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
    version: u16,
    features: u32,
}

impl Phone {
    fn new() -> Self {
        Self {
            identity: Identity::generate("phone").unwrap(),
            pinned: None,
            version: protocol::PROTOCOL_VERSION,
            features: !features::APP_CHANNEL,
        }
    }

    fn companion() -> Self {
        Self {
            features: u32::MAX,
            ..Self::new()
        }
    }

    fn old() -> Self {
        Self {
            version: 2,
            features: 0,
            ..Self::new()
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
                version: self.version,
                features: self.features,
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
    drop(session);
    wait_until(|| engine.state() == EngineState::Waiting);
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
fn text_needs_the_feature_and_the_keyboard() {
    let text = || ClientMessage::Text {
        text: "ユキ\u{1b}".into(),
    };
    let run = |config: &str, phone: Phone| {
        let backend = FakeBackend::default();
        let texts = backend.texts.clone();
        let mut engine = Engine::with_backend(Arc::new(backend), EngineOptions::default()).unwrap();
        engine.start(Target::Monitor(0), Some(config)).unwrap();
        let port = engine.info()["port"].as_u64().unwrap() as u16;
        let pin = engine.start_pairing(None);
        let mut session = phone
            .connect(SocketAddr::from(([127, 0, 0, 1], port)), Some(&pin))
            .unwrap();
        session.send(&text()).unwrap();
        sync(&mut session);
        drop(session);
        wait_until(|| engine.state() == EngineState::Waiting);
        texts.lock().unwrap().clone()
    };
    let open = r#"{"bind":"127.0.0.1","port":0,"discovery":false}"#;
    assert_eq!(run(open, Phone::new()), ["ユキ"]);
    assert!(run(open, Phone::old()).is_empty());
    let locked = r#"{"bind":"127.0.0.1","port":0,"discovery":false,"allowKeyboard":false}"#;
    assert!(run(locked, Phone::new()).is_empty());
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
    wait_until(|| events.lock().unwrap().len() == 5);
    let recorded = events.lock().unwrap().clone();
    assert_eq!(
        recorded[0],
        InputEvent::MouseMove { x: 0.5, y: 0.25 },
        "the cursor reaches the tap before the press"
    );
    assert_eq!(
        recorded[3],
        InputEvent::Key {
            vk: 0x11,
            down: true
        }
    );
    assert_eq!(
        recorded[4],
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

fn next_keyframe(session: &mut Session) {
    loop {
        if let ServerMessage::VideoFrame { flags, .. } = session.receive().unwrap()
            && flags & protocol::VIDEO_FLAG_KEYFRAME != 0
        {
            return;
        }
    }
}

#[test]
fn version_2_clients_still_stream_and_version_3_negotiates_features() {
    let (mut engine, address) = start_engine(FakeBackend::default(), None);
    let mut old = Phone::old();
    let pin = engine.start_pairing(None);
    let mut session = old.connect(address, Some(&pin)).expect("v2 pairs");
    assert_eq!(session.features, 0);
    next_keyframe(&mut session);
    old.pinned = Some(session.engine_fingerprint.clone());
    drop(session);
    wait_until(|| engine.state() == EngineState::Waiting);

    let mut phone = Phone::new();
    let pin = engine.start_pairing(None);
    let mut session = phone.connect(address, Some(&pin)).expect("v3 pairs");
    assert_eq!(
        session.features,
        features::STREAM_SETTINGS | features::PROBE | features::TEXT_INPUT
    );
    next_keyframe(&mut session);
    phone.pinned = Some(session.engine_fingerprint.clone());
    drop(session);
    wait_until(|| engine.state() == EngineState::Waiting);

    let mut future = Phone::new();
    future.version = protocol::PROTOCOL_VERSION + 1;
    let pin = engine.start_pairing(None);
    assert_eq!(
        rejected(future.connect(address, Some(&pin))),
        RejectReason::UnsupportedVersion
    );
}

#[test]
fn stream_settings_reach_the_hub_and_reset_on_disconnect() {
    let backend = FakeBackend::default();
    let hub = backend.hub.clone();
    let (mut engine, address) = start_engine(backend, None);
    let hub = hub.lock().unwrap().clone().unwrap();
    let settings = StreamSettings {
        max_width: 1280,
        max_height: 720,
        fps: 30,
        bitrate_kbps: 6_000,
        adaptive: true,
    };

    let pin = engine.start_pairing(None);
    let mut old = Phone::old().connect(address, Some(&pin)).unwrap();
    old.send(&ClientMessage::StreamSettings(settings)).unwrap();
    old.send(&ClientMessage::Ping { client_time: 1 }).unwrap();
    while !matches!(old.receive().unwrap(), ServerMessage::Pong { .. }) {}
    assert_eq!(
        hub.settings(),
        StreamSettings::default(),
        "v2 clients can't set it"
    );
    drop(old);
    wait_until(|| engine.state() == EngineState::Waiting);

    assert_eq!(engine.info()["bitrateKbps"], 12_000);
    let pin = engine.start_pairing(None);
    let mut session = Phone::new().connect(address, Some(&pin)).unwrap();
    session
        .send(&ClientMessage::StreamSettings(settings))
        .unwrap();
    wait_until(|| hub.settings() == settings);
    hub.set_bitrate_kbps(4_500);
    assert_eq!(
        engine.info()["bitrateKbps"],
        4_500,
        "reports the effective bitrate"
    );
    drop(session);
    wait_until(|| hub.settings() == StreamSettings::default());
}

#[test]
fn probe_sends_the_requested_bytes_once_per_cooldown_then_a_keyframe() {
    let (mut engine, address) = start_engine(FakeBackend::default(), None);
    let pin = engine.start_pairing(None);
    let mut session = Phone::new().connect(address, Some(&pin)).unwrap();
    next_keyframe(&mut session);

    let bytes = 3 * protocol::PROBE_CHUNK as u32 + 100;
    session.send(&ClientMessage::Probe { bytes }).unwrap();
    session.send(&ClientMessage::Probe { bytes }).unwrap();
    let mut received = 0;
    let done = loop {
        match session.receive().unwrap() {
            ServerMessage::ProbeData { data } => received += data.len(),
            ServerMessage::ProbeDone { bytes_sent, .. } => break bytes_sent,
            _ => {}
        }
    };
    assert_eq!(received, bytes as usize);
    assert_eq!(done, bytes);
    next_keyframe(&mut session);

    session
        .send(&ClientMessage::Ping { client_time: 9 })
        .unwrap();
    loop {
        match session.receive().unwrap() {
            ServerMessage::ProbeData { .. } | ServerMessage::ProbeDone { .. } => {
                panic!("the second probe inside the cooldown must be ignored")
            }
            ServerMessage::Pong { client_time: 9, .. } => break,
            _ => {}
        }
    }
}

fn listening_engine(backend: FakeBackend) -> (Engine, SocketAddr) {
    let mut engine = Engine::with_backend(Arc::new(backend), EngineOptions::default()).unwrap();
    engine
        .listen(Some(r#"{"bind":"127.0.0.1","port":0,"discovery":false}"#))
        .unwrap();
    let port = engine.info()["port"].as_u64().unwrap() as u16;
    (engine, SocketAddr::from(([127, 0, 0, 1], port)))
}

fn next_where<T>(session: &mut Session, mut pick: impl FnMut(ServerMessage) -> Option<T>) -> T {
    for _ in 0..500 {
        if let Some(found) = pick(session.receive().unwrap()) {
            return found;
        }
    }
    panic!("message never arrived");
}

fn app_reply(session: &mut Session, id: u32) -> serde_json::Value {
    let mut body = Vec::new();
    loop {
        let (more, chunk) = next_where(session, |message| match message {
            ServerMessage::AppReply {
                id: reply,
                more,
                chunk,
            } if reply == id => Some((more, chunk)),
            _ => None,
        });
        body.extend(chunk);
        if !more {
            return serde_json::from_slice(&body).unwrap();
        }
    }
}

fn sync(session: &mut Session) {
    session
        .send(&ClientMessage::Ping { client_time: 9 })
        .unwrap();
    next_where(session, |message| {
        matches!(message, ServerMessage::Pong { client_time: 9, .. }).then_some(())
    });
}

fn pressed(events: &Mutex<Vec<InputEvent>>, down: bool) -> bool {
    events.lock().unwrap().iter().any(
        |event| matches!(event, InputEvent::MouseButton { down: pressed, .. } if *pressed == down),
    )
}

fn tap() -> ClientMessage {
    ClientMessage::Pointer {
        action: PointerAction::Down,
        button: MouseButton::Left,
        x: 0.5,
        y: 0.5,
    }
}

#[test]
fn companion_stays_connected_across_attach_and_detach() {
    let backend = FakeBackend::default();
    let events = backend.events.clone();
    let (mut engine, address) = listening_engine(backend);
    assert_eq!(engine.state(), EngineState::Listening);
    let pin = engine.start_pairing(None);
    let mut session = Phone::companion().connect(address, Some(&pin)).unwrap();
    assert_ne!(session.features & features::APP_CHANNEL, 0);

    session
        .send(&ClientMessage::AppRequest {
            id: 1,
            body: br#"{"method":"library.list"}"#.to_vec(),
        })
        .unwrap();
    let mut requests = Vec::new();
    wait_until(|| {
        requests.extend(engine.app().take_requests());
        !requests.is_empty()
    });
    assert_eq!(requests[0].body["method"], "library.list");
    assert_eq!(requests[0].client.len(), 64);
    assert!(engine.app().reply(1, &serde_json::json!({ "items": [] })));
    assert_eq!(app_reply(&mut session, 1)["items"], serde_json::json!([]));
    assert!(
        engine
            .app()
            .event(&serde_json::json!({ "event": "game-session" }))
    );
    next_where(&mut session, |message| match message {
        ServerMessage::AppEvent { body } => Some(body),
        _ => None,
    });

    session.send(&tap()).unwrap();
    sync(&mut session);
    assert!(events.lock().unwrap().is_empty(), "no target, no input");

    for round in 0..2 {
        engine.attach(Target::Hwnd(0x1234), None).unwrap();
        assert_eq!(
            session.receive().unwrap(),
            ServerMessage::StreamActive { active: true },
            "round {round}"
        );
        assert!(matches!(
            session.receive().unwrap(),
            ServerMessage::VideoFormat { width: 1280, .. }
        ));
        next_keyframe(&mut session);
        session.send(&tap()).unwrap();
        wait_until(|| pressed(&events, true));

        engine.detach();
        next_where(&mut session, |message| {
            (message == ServerMessage::StreamActive { active: false }).then_some(())
        });
        wait_until(|| pressed(&events, false));
        events.lock().unwrap().clear();
        session.send(&tap()).unwrap();
        sync(&mut session);
        assert!(
            events.lock().unwrap().is_empty(),
            "detached input is dropped"
        );
    }
    assert_eq!(engine.state(), EngineState::Listening);
    assert!(engine.info()["client"].is_object());
}

#[test]
fn older_phones_only_stay_while_a_game_streams() {
    let (mut engine, address) = listening_engine(FakeBackend::default());
    let pin = engine.start_pairing(None);
    let mut phone = Phone::old();
    let mut session = phone.connect(address, Some(&pin)).unwrap();
    phone.pinned = Some(session.engine_fingerprint.clone());
    assert_eq!(
        next_where(&mut session, |message| match message {
            ServerMessage::Bye { reason } => Some(reason),
            _ => None,
        }),
        "waiting for a game"
    );

    engine.attach(Target::Monitor(0), None).unwrap();
    let mut session = phone.connect(address, None).unwrap();
    next_keyframe(&mut session);
    engine.detach();
    assert_eq!(
        next_where(&mut session, |message| match message {
            ServerMessage::StreamActive { .. } => panic!("old phones never see StreamActive"),
            ServerMessage::Bye { reason } => Some(reason),
            _ => None,
        }),
        "stream stopped"
    );
}

#[test]
fn app_requests_past_the_cap_are_busy_and_big_replies_interleave_with_video() {
    let (mut engine, address) = listening_engine(FakeBackend::default());
    engine.attach(Target::Monitor(0), None).unwrap();
    let pin = engine.start_pairing(None);
    let mut session = Phone::companion().connect(address, Some(&pin)).unwrap();
    next_keyframe(&mut session);

    for id in 0..=16 {
        session
            .send(&ClientMessage::AppRequest {
                id,
                body: b"{}".to_vec(),
            })
            .unwrap();
    }
    assert_eq!(app_reply(&mut session, 16)["error"]["code"], "busy");
    let mut requests = Vec::new();
    wait_until(|| {
        requests.extend(engine.app().take_requests());
        requests.len() == 16
    });

    let big = serde_json::json!({ "page": "x".repeat(1 << 20) });
    assert!(engine.app().reply(0, &big));
    assert!(!engine.app().reply(99, &big), "unknown ids are dropped");
    let mut chunks = 0;
    let mut video_between = 0;
    loop {
        match session.receive().unwrap() {
            ServerMessage::AppReply { id: 0, more, .. } => {
                chunks += 1;
                if !more {
                    break;
                }
            }
            ServerMessage::VideoFrame { .. } if chunks > 0 => video_between += 1,
            _ => {}
        }
    }
    assert!(chunks >= 16, "{chunks} chunks");
    assert!(video_between > 0, "video kept flowing during the reply");
}

#[test]
fn lost_capture_stops_video_and_keeps_the_phone() {
    let backend = FakeBackend::default();
    let broken = backend.broken.clone();
    let (mut engine, address) = listening_engine(backend);
    let pin = engine.start_pairing(None);
    let mut session = Phone::companion().connect(address, Some(&pin)).unwrap();

    engine.attach(Target::Hwnd(0x1234), None).unwrap();
    assert_eq!(
        session.receive().unwrap(),
        ServerMessage::StreamActive { active: true }
    );
    next_keyframe(&mut session);

    broken.store(true, Ordering::Release);
    assert_eq!(engine.state(), EngineState::Failed);
    let info = libxe54::api::handle(&mut engine, r#"{"cmd":"info"}"#);
    assert_eq!(info["info"]["state"], "listening");
    assert_eq!(info["info"]["lastError"], "the game window was closed");
    assert!(info["info"]["target"].is_null());
    next_where(&mut session, |message| {
        (message == ServerMessage::StreamActive { active: false }).then_some(())
    });

    broken.store(false, Ordering::Release);
    engine.attach(Target::Hwnd(0x5678), None).unwrap();
    next_where(&mut session, |message| {
        (message == ServerMessage::StreamActive { active: true }).then_some(())
    });
    next_keyframe(&mut session);
    assert!(engine.info()["client"].is_object(), "still connected");
}
