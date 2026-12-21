use crate::app::AppChannel;
use crate::config::StreamConfig;
use crate::discovery::{self, Discovery};
use crate::hub::Hub;
use crate::input::{InputFactory, InputSlot, KeyPolicy};
use crate::pairing::{self, PairingWindow, WindowState};
use crate::server::{AuthState, Server, ServerOptions, ServerStatus};
use crate::store::{PairedDevice, Store};
use crate::tls;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Target {
    Hwnd(isize),
    Monitor(u32),
}

pub trait Backend: Send + Sync {
    fn start(
        &self,
        target: Target,
        config: &StreamConfig,
        hub: Arc<Hub>,
    ) -> Result<Box<dyn Pipeline>, String>;

    fn input_factory(&self, target: Target, config: &StreamConfig) -> InputFactory;
}

pub trait Pipeline: Send {
    fn failure(&self) -> Option<String>;
    fn encoder(&self) -> String;
    fn stop(self: Box<Self>);
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct EngineOptions {
    pub state_dir: Option<PathBuf>,
}

impl EngineOptions {
    pub fn from_json(json: Option<&str>) -> Result<Self, String> {
        match json.map(str::trim).filter(|json| !json.is_empty()) {
            Some(json) => serde_json::from_str(json).map_err(|error| error.to_string()),
            None => Ok(Self::default()),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum EngineState {
    Idle = 0,
    Waiting = 1,
    Streaming = 2,
    Failed = 3,
    Listening = 4,
}

impl EngineState {
    pub fn name(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Waiting => "waiting",
            Self::Streaming => "streaming",
            Self::Failed => "failed",
            Self::Listening => "listening",
        }
    }
}

struct Stream {
    target: Target,
    config: StreamConfig,
    pipeline: Box<dyn Pipeline>,
}

struct Listening {
    config: StreamConfig,
    hub: Arc<Hub>,
    status: Arc<ServerStatus>,
    inputs: Arc<InputSlot>,
    server: Server,
    discovery: Option<Discovery>,
    stream: Option<Stream>,
}

impl Listening {
    fn detach(&mut self) {
        if let Some(stream) = self.stream.take() {
            self.inputs.set(None);
            stream.pipeline.stop();
            self.hub.set_streaming(false);
        }
    }

    fn shutdown(mut self) {
        // Network first so the client gets a clean goodbye, then capture.
        self.server.stop();
        self.discovery.take();
        self.detach();
    }
}

pub struct Engine {
    backend: Arc<dyn Backend>,
    auth: Arc<Mutex<AuthState>>,
    tls: Arc<rustls::ServerConfig>,
    fingerprint: String,
    app: Arc<AppChannel>,
    running: Option<Listening>,
    last_error: String,
}

impl Engine {
    pub fn new(options: EngineOptions) -> Result<Self, String> {
        Self::with_backend(crate::platform_backend(), options)
    }

    pub fn with_backend(backend: Arc<dyn Backend>, options: EngineOptions) -> Result<Self, String> {
        let (store, identity) = Store::open(options.state_dir, "Xenon")?;
        let tls = tls::server_config(&identity)?;
        Ok(Self {
            backend,
            auth: Arc::new(Mutex::new(AuthState {
                store,
                window: None,
                server_fingerprint: identity.fingerprint.clone(),
            })),
            tls,
            fingerprint: identity.fingerprint,
            app: Arc::new(AppChannel::default()),
            running: None,
            last_error: String::new(),
        })
    }

    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    pub fn last_error(&self) -> &str {
        &self.last_error
    }

    pub fn app(&self) -> &AppChannel {
        &self.app
    }

    fn fail(&mut self, message: String) -> Result<(), String> {
        log::error!("{message}");
        self.last_error = message.clone();
        Err(message)
    }

    /// Starts the server and discovery without capturing anything. A no-op when already
    /// listening with the same config, so connected phones stay connected.
    pub fn listen(&mut self, config_json: Option<&str>) -> Result<(), String> {
        let config = match StreamConfig::from_json(config_json) {
            Ok(config) => config,
            Err(error) => return self.fail(format!("invalid config: {error}")),
        };
        if self
            .running
            .as_ref()
            .is_some_and(|running| running.config == config)
        {
            return Ok(());
        }
        self.stop();
        let ip: IpAddr = match config.bind.parse() {
            Ok(ip) => ip,
            Err(_) => return self.fail(format!("invalid bind address {}", config.bind)),
        };
        let hub = Arc::new(Hub::default());
        let status = Arc::new(ServerStatus::default());
        let inputs = Arc::new(InputSlot::default());
        let server = Server::start(
            SocketAddr::new(ip, config.port),
            self.tls.clone(),
            self.auth.clone(),
            hub.clone(),
            inputs.clone(),
            self.app.clone(),
            status.clone(),
            ServerOptions {
                server_name: config.server_name.clone(),
                keys: KeyPolicy {
                    keyboard: config.allow_keyboard,
                    system_keys: config.allow_system_keys,
                },
            },
        );
        let server = match server {
            Ok(server) => server,
            Err(error) => {
                return self.fail(format!("could not listen on port {}: {error}", config.port));
            }
        };
        let port = server.local_addr().port();
        let discovery = if config.discovery {
            Discovery::start(
                SocketAddr::new(ip, port.wrapping_add(1)),
                port,
                config.server_name.clone(),
                self.fingerprint[..16].to_string(),
                status.clone(),
            )
            .map_err(|error| log::warn!("discovery is off: {error}"))
            .ok()
        } else {
            None
        };
        self.last_error.clear();
        self.running = Some(Listening {
            config,
            hub,
            status,
            inputs,
            server,
            discovery,
            stream: None,
        });
        Ok(())
    }

    /// Captures `target` for the connected phone, replacing any current target.
    pub fn attach(&mut self, target: Target, config_json: Option<&str>) -> Result<(), String> {
        let Some(running) = self.running.as_mut() else {
            return self.fail("attach needs listen first".into());
        };
        let config = match running.config.for_attach(config_json) {
            Ok(config) => config,
            Err(error) => return self.fail(format!("invalid config: {error}")),
        };
        running.detach();
        running.hub.set_streaming(true);
        match self.backend.start(target, &config, running.hub.clone()) {
            Ok(pipeline) => {
                running
                    .inputs
                    .set(Some(self.backend.input_factory(target, &config)));
                running.stream = Some(Stream {
                    target,
                    config,
                    pipeline,
                });
                self.last_error.clear();
                Ok(())
            }
            Err(error) => {
                running.hub.set_streaming(false);
                self.fail(format!("could not start capture: {error}"))
            }
        }
    }

    pub fn reap(&mut self) {
        let Some(running) = self.running.as_mut() else {
            return;
        };
        let Some(failure) = running
            .stream
            .as_ref()
            .and_then(|stream| stream.pipeline.failure())
        else {
            return;
        };
        running.detach();
        self.last_error = failure;
    }

    /// Stops capturing. The server keeps listening and phones stay connected.
    pub fn detach(&mut self) {
        if let Some(running) = self.running.as_mut() {
            running.detach();
        }
    }

    pub fn start(&mut self, target: Target, config_json: Option<&str>) -> Result<(), String> {
        self.stop();
        self.listen(config_json)?;
        let attached = self.attach(target, None);
        if attached.is_err() {
            self.stop();
        }
        attached
    }

    pub fn stop(&mut self) {
        if let Some(running) = self.running.take() {
            running.shutdown();
        }
    }

    pub fn state(&self) -> EngineState {
        let Some(running) = &self.running else {
            return EngineState::Idle;
        };
        let Some(stream) = &running.stream else {
            return EngineState::Listening;
        };
        if stream.pipeline.failure().is_some() {
            return EngineState::Failed;
        }
        if running.status.client().is_some() {
            EngineState::Streaming
        } else {
            EngineState::Waiting
        }
    }

    pub fn start_pairing(&mut self, ttl: Option<Duration>) -> String {
        let window = PairingWindow::open(ttl.unwrap_or(pairing::DEFAULT_TTL));
        let pin = window.pin().to_string();
        self.auth.lock().unwrap().window = Some(window);
        pin
    }

    pub fn stop_pairing(&mut self) {
        self.auth.lock().unwrap().window = None;
    }

    pub fn devices(&self) -> Vec<PairedDevice> {
        self.auth.lock().unwrap().store.devices().to_vec()
    }

    pub fn forget_device(&mut self, fingerprint: &str) -> bool {
        self.auth.lock().unwrap().store.forget(fingerprint)
    }

    pub fn forget_all_devices(&mut self) {
        self.auth.lock().unwrap().store.forget_all();
    }

    fn pairing_info(&self) -> Value {
        let mut auth = self.auth.lock().unwrap();
        let open = auth
            .window
            .as_ref()
            .is_some_and(|window| window.state(Instant::now()) == WindowState::Open);
        if !open {
            auth.window = None;
            return json!({ "active": false });
        }
        let window = auth.window.as_ref().expect("open window");
        json!({
            "active": true,
            "pin": window.pin(),
            "secondsLeft": window.remaining().as_secs(),
        })
    }

    pub fn info(&self) -> Value {
        let state = self.state();
        let pairing = self.pairing_info();
        let Some(running) = &self.running else {
            return json!({
                "state": state.name(),
                "fingerprint": self.fingerprint,
                "pairing": pairing,
                "lastError": self.last_error,
            });
        };
        let stream = running.stream.as_ref();
        let config = stream.map_or(&running.config, |stream| &stream.config);
        let format = running.hub.video_format();
        json!({
            "state": state.name(),
            "fingerprint": self.fingerprint,
            "pairing": pairing,
            "target": stream.map(|stream| stream.target),
            "port": running.server.local_addr().port(),
            "discoveryPort": running.discovery.as_ref().map(|discovery| discovery.local_addr().port()),
            "address": discovery::lan_address().map(|ip| ip.to_string()),
            "serverName": running.config.server_name,
            "encoder": stream.map(|stream| stream.pipeline.encoder()),
            "width": format.map(|format| format.width),
            "height": format.map(|format| format.height),
            "fps": format.map_or(config.fps, |format| format.fps),
            "bitrateKbps": match running.hub.bitrate_kbps() {
                0 => config.bitrate_kbps,
                kbps => kbps,
            },
            "framesSent": running.hub.frames_sent(),
            "client": running.status.client(),
            "failure": stream.and_then(|stream| stream.pipeline.failure()),
            "lastError": self.last_error,
        })
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.stop();
    }
}

pub struct UnsupportedBackend;

impl Backend for UnsupportedBackend {
    fn start(&self, _: Target, _: &StreamConfig, _: Arc<Hub>) -> Result<Box<dyn Pipeline>, String> {
        Err("screen capture is only available on Windows".into())
    }

    fn input_factory(&self, _: Target, _: &StreamConfig) -> InputFactory {
        struct Nothing;
        impl crate::input::InputSink for Nothing {
            fn inject(&mut self, _: crate::input::InputEvent) {}
        }
        Box::new(|| Box::new(Nothing))
    }
}
