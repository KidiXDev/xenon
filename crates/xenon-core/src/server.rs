use crate::app::AppChannel;
use crate::hub::{Hub, Outgoing};
use crate::input::{self, InputSlot, KeyPolicy, SessionInput};
use crate::netpolicy;
use crate::pairing::{PIN_DIGITS, PairingWindow, ServerPairing, WindowState};
use crate::protocol::{
    self, CODEC_H264, ClientMessage, FrameReader, Hello, MAX_CLIENT_MESSAGE, MIN_PROTOCOL_VERSION,
    PROBE_CHUNK, PROTOCOL_VERSION, RejectReason, ServerMessage, features, server_type,
};
use crate::store::{Store, unix_now};
use crate::tls;
use rustls::{ServerConfig, ServerConnection, StreamOwned};
use serde::Serialize;
use std::io::{self, ErrorKind, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, TryRecvError, sync_channel};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use zeroize::Zeroizing;

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
const PIN_ENTRY_TIMEOUT: Duration = Duration::from_secs(120);
const ACCEPT_POLL: Duration = Duration::from_millis(50);
const IDLE_WAIT: Duration = Duration::from_millis(2);
const MAX_PENDING: usize = 4;
const QUEUE: usize = 64;
const MAX_PROBE_BYTES: u32 = 32 * 1024 * 1024;
const PROBE_COOLDOWN: Duration = Duration::from_secs(10);
pub const SERVER_FEATURES: u32 =
    features::STREAM_SETTINGS | features::PROBE | features::APP_CHANNEL | features::TEXT_INPUT;

pub fn negotiate(hello: &Hello) -> u32 {
    if hello.version >= 3 {
        hello.features & SERVER_FEATURES
    } else {
        0
    }
}

struct Probe {
    remaining: usize,
    sent: usize,
    started: Instant,
}

struct SessionState {
    features: u32,
    probe: Option<Probe>,
    last_probe: Option<Instant>,
}

impl SessionState {
    fn allows(&self, feature: u32) -> bool {
        self.features & feature != 0
    }

    fn start_probe(&mut self, bytes: u32, now: Instant) -> bool {
        let cooling = self
            .last_probe
            .is_some_and(|last| now.duration_since(last) < PROBE_COOLDOWN);
        if bytes == 0 || cooling || self.probe.is_some() {
            return false;
        }
        self.last_probe = Some(now);
        self.probe = Some(Probe {
            remaining: bytes.min(MAX_PROBE_BYTES) as usize,
            sent: 0,
            started: now,
        });
        true
    }
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ClientInfo {
    pub address: String,
    pub device_name: String,
    pub fingerprint: String,
    pub screen_width: u16,
    pub screen_height: u16,
    pub connected_at_unix: u64,
}

#[derive(Default)]
pub struct ServerStatus {
    client: Mutex<Option<ClientInfo>>,
}

impl ServerStatus {
    pub fn client(&self) -> Option<ClientInfo> {
        self.client.lock().unwrap().clone()
    }
}

pub struct AuthState {
    pub store: Store,
    pub window: Option<PairingWindow>,
    pub server_fingerprint: String,
}

#[derive(Clone)]
pub struct ServerOptions {
    pub server_name: String,
    pub keys: KeyPolicy,
}

struct Shared {
    tls: Arc<ServerConfig>,
    auth: Arc<Mutex<AuthState>>,
    hub: Arc<Hub>,
    inputs: Arc<InputSlot>,
    app: Arc<AppChannel>,
    status: Arc<ServerStatus>,
    options: ServerOptions,
    stop: AtomicBool,
    pending: AtomicUsize,
}

pub struct Server {
    shared: Arc<Shared>,
    accept: Option<JoinHandle<()>>,
    local_addr: SocketAddr,
}

impl Server {
    #[allow(clippy::too_many_arguments)]
    pub fn start(
        bind: SocketAddr,
        tls: Arc<ServerConfig>,
        auth: Arc<Mutex<AuthState>>,
        hub: Arc<Hub>,
        inputs: Arc<InputSlot>,
        app: Arc<AppChannel>,
        status: Arc<ServerStatus>,
        options: ServerOptions,
    ) -> io::Result<Self> {
        let listener = TcpListener::bind(bind)?;
        listener.set_nonblocking(true)?;
        let local_addr = listener.local_addr()?;
        let shared = Arc::new(Shared {
            tls,
            auth,
            hub,
            inputs,
            app,
            status,
            options,
            stop: AtomicBool::new(false),
            pending: AtomicUsize::new(0),
        });
        let accept = {
            let shared = shared.clone();
            std::thread::Builder::new()
                .name("xenon-accept".into())
                .spawn(move || accept_loop(listener, shared))?
        };
        Ok(Self {
            shared,
            accept: Some(accept),
            local_addr,
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub fn stop(&mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        if let Some(accept) = self.accept.take() {
            let _ = accept.join();
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.shutdown();
    }
}

struct PendingGuard<'a>(Option<&'a AtomicUsize>);

impl PendingGuard<'_> {
    fn release(&mut self) {
        if let Some(counter) = self.0.take() {
            counter.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

impl Drop for PendingGuard<'_> {
    fn drop(&mut self) {
        self.release();
    }
}

fn accept_loop(listener: TcpListener, shared: Arc<Shared>) {
    let mut sessions: Vec<JoinHandle<()>> = Vec::new();
    while !shared.stop.load(Ordering::Acquire) {
        let (stream, peer) = match listener.accept() {
            Ok(accepted) => accepted,
            Err(error) if error.kind() == ErrorKind::WouldBlock => {
                std::thread::sleep(ACCEPT_POLL);
                continue;
            }
            Err(error) => {
                log::warn!("accept failed: {error}");
                std::thread::sleep(ACCEPT_POLL);
                continue;
            }
        };
        if !netpolicy::is_local_peer(peer.ip()) {
            log::warn!("refused {peer}: not on the local network");
            let _ = stream.shutdown(Shutdown::Both);
            continue;
        }
        if shared.pending.fetch_add(1, Ordering::AcqRel) >= MAX_PENDING {
            shared.pending.fetch_sub(1, Ordering::AcqRel);
            log::warn!("refused {peer}: too many connections being set up");
            let _ = stream.shutdown(Shutdown::Both);
            continue;
        }
        let session_shared = shared.clone();
        let spawned = std::thread::Builder::new()
            .name("xenon-session".into())
            .spawn(move || {
                if let Err(error) = session(stream, peer, &session_shared) {
                    log::info!("session with {peer} ended: {error}");
                }
            });
        match spawned {
            Ok(handle) => sessions.push(handle),
            Err(error) => {
                shared.pending.fetch_sub(1, Ordering::AcqRel);
                log::error!("could not start a session thread: {error}");
            }
        }
        sessions.retain(|handle| !handle.is_finished());
    }
    for handle in sessions {
        let _ = handle.join();
    }
}

type Tls = StreamOwned<ServerConnection, TcpStream>;

fn send(tls: &mut Tls, message: &ServerMessage) -> io::Result<()> {
    let (ty, payload) = message.encode();
    protocol::write_frame(tls, ty, &payload)?;
    tls.flush()
}

fn receive(tls: &mut Tls) -> io::Result<ClientMessage> {
    let (ty, payload) = protocol::read_frame_limited(tls, MAX_CLIENT_MESSAGE)?;
    Ok(ClientMessage::decode(ty, &payload)?)
}

fn reject(tls: &mut Tls, reason: RejectReason, message: &str) -> io::Error {
    let _ = send(
        tls,
        &ServerMessage::Reject {
            reason,
            message: message.into(),
        },
    );
    tls.conn.send_close_notify();
    let _ = tls.conn.complete_io(&mut tls.sock);
    let _ = tls.sock.shutdown(Shutdown::Both);
    io::Error::new(ErrorKind::PermissionDenied, message.to_string())
}

fn session(socket: TcpStream, peer: SocketAddr, shared: &Arc<Shared>) -> io::Result<()> {
    let mut pending = PendingGuard(Some(&shared.pending));
    socket.set_nonblocking(false)?;
    socket.set_nodelay(true)?;
    socket.set_read_timeout(Some(HANDSHAKE_TIMEOUT))?;
    socket.set_write_timeout(Some(HANDSHAKE_TIMEOUT))?;
    let connection = ServerConnection::new(shared.tls.clone()).map_err(io::Error::other)?;
    let mut tls = StreamOwned::new(connection, socket);
    let deadline = Instant::now() + HANDSHAKE_TIMEOUT;
    while tls.conn.is_handshaking() {
        if Instant::now() > deadline {
            return Err(io::Error::new(
                ErrorKind::TimedOut,
                "TLS handshake timed out",
            ));
        }
        tls.conn.complete_io(&mut tls.sock)?;
    }
    let client_fp = tls::peer_fingerprint(tls.conn.peer_certificates())
        .ok_or_else(|| io::Error::new(ErrorKind::PermissionDenied, "no client certificate"))?;

    let hello = match receive(&mut tls) {
        Ok(ClientMessage::Hello(hello)) => hello,
        _ => {
            return Err(reject(
                &mut tls,
                RejectReason::BadHandshake,
                "expected hello",
            ));
        }
    };
    if !(MIN_PROTOCOL_VERSION..=PROTOCOL_VERSION).contains(&hello.version) {
        return Err(reject(
            &mut tls,
            RejectReason::UnsupportedVersion,
            &format!("this engine speaks protocols {MIN_PROTOCOL_VERSION} to {PROTOCOL_VERSION}"),
        ));
    }
    if shared.status.client().is_some() {
        return Err(reject(
            &mut tls,
            RejectReason::Busy,
            "another device is connected",
        ));
    }

    let paired = shared.auth.lock().unwrap().store.is_paired(&client_fp);
    if paired {
        shared.auth.lock().unwrap().store.touch(&client_fp);
    } else {
        pair(&mut tls, shared, &client_fp, &hello)?;
    }

    {
        let mut client = shared.status.client.lock().unwrap();
        if client.is_some() {
            drop(client);
            return Err(reject(
                &mut tls,
                RejectReason::Busy,
                "another device is connected",
            ));
        }
        *client = Some(ClientInfo {
            address: peer.to_string(),
            device_name: hello.device_name.chars().take(64).collect(),
            fingerprint: client_fp.clone(),
            screen_width: hello.screen_width,
            screen_height: hello.screen_height,
            connected_at_unix: unix_now(),
        });
    }
    pending.release();
    log::info!("{} connected from {peer}", hello.device_name);
    let features = negotiate(&hello);
    let result = send(
        &mut tls,
        &ServerMessage::Welcome {
            version: hello.version,
            codec: CODEC_H264,
            server_name: shared.options.server_name.clone(),
            features,
        },
    )
    .and_then(|()| stream_to_client(tls, shared, features, &client_fp));
    shared.hub.detach();
    *shared.status.client.lock().unwrap() = None;
    log::info!("{peer} disconnected");
    result
}

fn pair(tls: &mut Tls, shared: &Shared, client_fp: &str, hello: &Hello) -> io::Result<()> {
    let (pin, seconds_left, server_fp) = {
        let auth = shared.auth.lock().unwrap();
        match &auth.window {
            Some(window) if window.state(Instant::now()) == WindowState::Open => (
                Zeroizing::new(window.pin().to_string()),
                window.remaining().as_secs() as u32,
                auth.server_fingerprint.clone(),
            ),
            _ => {
                drop(auth);
                return Err(reject(
                    tls,
                    RejectReason::NotPaired,
                    "this device isn't paired; start pairing on the PC first",
                ));
            }
        }
    };
    send(
        tls,
        &ServerMessage::PairRequired {
            digits: PIN_DIGITS as u8,
            seconds_left,
        },
    )?;
    let entry_timeout = PIN_ENTRY_TIMEOUT.min(Duration::from_secs(seconds_left.max(1).into()));
    tls.sock.set_read_timeout(Some(entry_timeout))?;
    let msg_a = match receive(tls) {
        Ok(ClientMessage::PairRequest { message }) => message,
        _ => {
            return Err(reject(
                tls,
                RejectReason::BadHandshake,
                "expected a pairing request",
            ));
        }
    };
    tls.sock.set_read_timeout(Some(HANDSHAKE_TIMEOUT))?;
    let pairing = ServerPairing::start(&pin);
    send(
        tls,
        &ServerMessage::PairChallenge {
            message: pairing.message().to_vec(),
        },
    )?;
    let mac = match receive(tls) {
        Ok(ClientMessage::PairConfirm { mac }) => mac,
        _ => {
            return Err(reject(
                tls,
                RejectReason::BadHandshake,
                "expected a confirmation",
            ));
        }
    };
    let keys = pairing.finish(&msg_a, &server_fp, client_fp);
    let mut auth = shared.auth.lock().unwrap();
    // The window may have closed or been replaced while the user typed.
    let still_open = auth.window.as_ref().is_some_and(|window| {
        window.state(Instant::now()) == WindowState::Open && window.pin() == pin.as_str()
    });
    let verified = keys.as_ref().is_some_and(|keys| keys.verify_client(&mac));
    if !(still_open && verified) {
        let closed = match auth.window.as_mut() {
            Some(window) if still_open => window.record_failure() == WindowState::Closed,
            _ => true,
        };
        if closed {
            auth.window = None;
        }
        drop(auth);
        log::warn!("failed pairing attempt from {}", hello.device_name);
        return Err(if closed {
            reject(
                tls,
                RejectReason::PairingClosed,
                "pairing closed; show a new PIN on the PC",
            )
        } else {
            reject(tls, RejectReason::PairingFailed, "wrong PIN")
        });
    }
    // One PIN pairs one device.
    auth.window = None;
    auth.store.add(client_fp, &hello.device_name);
    drop(auth);
    let keys = keys.expect("verified keys");
    send(
        tls,
        &ServerMessage::PairConfirm {
            mac: keys.server_mac(),
        },
    )?;
    log::info!("paired {}", hello.device_name);
    Ok(())
}

fn say_bye(connection: &mut ServerConnection, reason: &str) {
    let (ty, payload) = ServerMessage::Bye {
        reason: reason.into(),
    }
    .encode();
    let _ = protocol::write_frame(&mut connection.writer(), ty, &payload);
}

fn stream_to_client(
    tls: Tls,
    shared: &Arc<Shared>,
    features: u32,
    client_fp: &str,
) -> io::Result<()> {
    let StreamOwned {
        conn: mut connection,
        sock: mut socket,
    } = tls;
    socket.set_nonblocking(true)?;
    connection.set_buffer_limit(None);
    let state = SessionState {
        features,
        probe: None,
        last_probe: None,
    };
    let app_client = state.allows(features::APP_CHANNEL);
    let (tx, rx) = sync_channel::<Outgoing>(QUEUE);
    shared.hub.attach(tx);
    let result = if !app_client && !shared.hub.streaming() {
        // Clients without the app channel only stay while a game streams.
        say_bye(&mut connection, "waiting for a game");
        Ok(())
    } else {
        if app_client {
            shared.app.open(client_fp);
        }
        let mut input = SessionInput::new(shared.inputs.clone());
        let mut frames = FrameReader::new(MAX_CLIENT_MESSAGE);
        let mut state = state;
        let result = session_loop(
            &mut connection,
            &mut socket,
            &rx,
            &mut frames,
            &mut input,
            &mut state,
            shared,
        );
        input.release();
        if app_client {
            shared.app.close();
        }
        result
    };
    if shared.stop.load(Ordering::Acquire) {
        say_bye(&mut connection, "stream stopped");
    }
    connection.send_close_notify();
    let _ = socket.set_nonblocking(false);
    let _ = socket.set_write_timeout(Some(Duration::from_millis(500)));
    while connection.wants_write() {
        if connection.write_tls(&mut socket).is_err() {
            break;
        }
    }
    let _ = socket.shutdown(Shutdown::Both);
    result
}

fn session_loop(
    connection: &mut ServerConnection,
    socket: &mut TcpStream,
    rx: &Receiver<Outgoing>,
    frames: &mut FrameReader,
    input: &mut SessionInput,
    state: &mut SessionState,
    shared: &Shared,
) -> io::Result<()> {
    let app_client = state.allows(features::APP_CHANNEL);
    let mut plain = [0_u8; 4096];
    let filler = vec![0_u8; PROBE_CHUNK];
    loop {
        if shared.stop.load(Ordering::Acquire) {
            return Ok(());
        }
        // Releases held keys and buttons as soon as the target changes.
        input.current();
        let mut busy = false;

        match connection.read_tls(socket) {
            Ok(0) => return Ok(()),
            Ok(_) => {
                busy = true;
                connection
                    .process_new_packets()
                    .map_err(|error| io::Error::new(ErrorKind::InvalidData, error))?;
                loop {
                    match connection.reader().read(&mut plain) {
                        Ok(0) => return Ok(()),
                        Ok(count) => frames.push(&plain[..count]),
                        Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                        Err(error) => return Err(error),
                    }
                }
                while let Some((ty, payload)) = frames.next_frame()? {
                    if !handle_message(connection, input, state, shared, ty, &payload)? {
                        return Ok(());
                    }
                }
            }
            Err(error) if error.kind() == ErrorKind::WouldBlock => {}
            Err(error) => return Err(error),
        }

        if !connection.wants_write() && write_probe(connection, state, &filler, shared)? {
            busy = true;
        }
        // Backpressure: a slow client makes the hub skip to the next keyframe.
        if !connection.wants_write() {
            for _ in 0..8 {
                match rx.try_recv() {
                    Ok(outgoing) => {
                        if !forward(connection, outgoing, app_client)? {
                            return Ok(());
                        }
                        busy = true;
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => return Ok(()),
                }
            }
        }
        // App replies only go out when no media is waiting, one chunk at a time.
        if app_client
            && !connection.wants_write()
            && let Some(message) = shared.app.next_message()
        {
            let (ty, payload) = message.encode();
            protocol::write_frame(&mut connection.writer(), ty, &payload)?;
            busy = true;
        }
        while connection.wants_write() {
            match connection.write_tls(socket) {
                Ok(_) => busy = true,
                Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                Err(error) => return Err(error),
            }
        }
        if !busy {
            if connection.wants_write() {
                std::thread::sleep(IDLE_WAIT);
                continue;
            }
            match rx.recv_timeout(IDLE_WAIT) {
                Ok(outgoing) => {
                    if !forward(connection, outgoing, app_client)? {
                        return Ok(());
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return Ok(()),
            }
        }
    }
}

/// Writes one hub message. Returns false when a client without the app channel must leave
/// because the stream stopped.
fn forward(
    connection: &mut ServerConnection,
    outgoing: Outgoing,
    app_client: bool,
) -> io::Result<bool> {
    match outgoing {
        Outgoing::Control(ServerMessage::StreamActive { active }) if !app_client => {
            if !active {
                say_bye(connection, "stream stopped");
            }
            Ok(active)
        }
        outgoing => write_outgoing(connection, outgoing).map(|()| true),
    }
}

/// Sends the next probe chunk, or the closing `ProbeDone`. Returns whether it wrote.
fn write_probe(
    connection: &mut ServerConnection,
    state: &mut SessionState,
    filler: &[u8],
    shared: &Shared,
) -> io::Result<bool> {
    let Some(probe) = state.probe.as_mut() else {
        return Ok(false);
    };
    let mut writer = connection.writer();
    if probe.remaining > 0 {
        let chunk = probe.remaining.min(filler.len());
        protocol::write_frame(&mut writer, server_type::PROBE_DATA, &filler[..chunk])?;
        probe.remaining -= chunk;
        probe.sent += chunk;
        return Ok(true);
    }
    let (ty, payload) = ServerMessage::ProbeDone {
        bytes_sent: probe.sent as u32,
        engine_micros: probe.started.elapsed().as_micros() as u64,
    }
    .encode();
    protocol::write_frame(&mut writer, ty, &payload)?;
    state.probe = None;
    shared.hub.set_paused(false);
    Ok(true)
}

fn handle_message(
    connection: &mut ServerConnection,
    input: &mut SessionInput,
    state: &mut SessionState,
    shared: &Shared,
    ty: u8,
    payload: &[u8],
) -> io::Result<bool> {
    let message = match ClientMessage::decode(ty, payload) {
        Ok(message) => message,
        Err(error) => {
            log::debug!("ignoring client message: {error}");
            return Ok(true);
        }
    };
    match message {
        ClientMessage::Bye => return Ok(false),
        ClientMessage::RequestKeyframe => shared.hub.request_keyframe(),
        ClientMessage::Ping { client_time } => {
            let server_time = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|elapsed| elapsed.as_micros() as u64)
                .unwrap_or(0);
            let (ty, payload) = ServerMessage::Pong {
                client_time,
                server_time,
            }
            .encode();
            protocol::write_frame(&mut connection.writer(), ty, &payload)?;
        }
        ClientMessage::StreamSettings(settings) if state.allows(features::STREAM_SETTINGS) => {
            shared.hub.set_settings(settings);
        }
        ClientMessage::Probe { bytes } if state.allows(features::PROBE) => {
            if state.start_probe(bytes, Instant::now()) {
                shared.hub.set_paused(true);
            }
        }
        ClientMessage::AppRequest { id, body } if state.allows(features::APP_CHANNEL) => {
            shared.app.request(id, &body);
        }
        ClientMessage::Text { text } if state.allows(features::TEXT_INPUT) => {
            if let Some(text) = input::typeable_text(&text, shared.options.keys)
                && let Some(input) = input.current()
            {
                input.text(&text);
            }
        }
        ClientMessage::KeyCombo { keys } => {
            if keys.iter().all(|key| shared.options.keys.allows(*key))
                && let Some(input) = input.current()
            {
                input.combo(&keys);
            }
        }
        other => {
            if let Some(event) = input::from_message(&other, shared.options.keys)
                && let Some(input) = input.current()
            {
                input.inject(event);
            }
        }
    }
    Ok(true)
}

fn write_outgoing(connection: &mut ServerConnection, outgoing: Outgoing) -> io::Result<()> {
    let mut writer = connection.writer();
    match outgoing {
        Outgoing::Video {
            pts_us,
            keyframe,
            data,
        } => {
            let flags = if keyframe {
                protocol::VIDEO_FLAG_KEYFRAME
            } else {
                0
            };
            write_media(
                &mut writer,
                server_type::VIDEO_FRAME,
                pts_us,
                Some(flags),
                &data,
            )
        }
        Outgoing::Audio { pts_us, data } => {
            write_media(&mut writer, server_type::AUDIO_FRAME, pts_us, None, &data)
        }
        Outgoing::Control(message) => {
            let (ty, payload) = message.encode();
            protocol::write_frame(&mut writer, ty, &payload)
        }
    }
}

fn write_media(
    writer: &mut impl Write,
    ty: u8,
    pts_us: u64,
    flags: Option<u8>,
    data: &[u8],
) -> io::Result<()> {
    let header_size = 8 + usize::from(flags.is_some());
    let length = 1 + header_size + data.len();
    if length > protocol::MAX_MESSAGE {
        log::warn!("dropping a {length}-byte frame that exceeds the message limit");
        return Ok(());
    }
    writer.write_all(&(length as u32).to_be_bytes())?;
    writer.write_all(&[ty])?;
    writer.write_all(&pts_us.to_be_bytes())?;
    if let Some(flags) = flags {
        writer.write_all(&[flags])?;
    }
    writer.write_all(data)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hello(version: u16, features: u32) -> Hello {
        Hello {
            version,
            device_name: "phone".into(),
            screen_width: 1,
            screen_height: 1,
            features,
        }
    }

    #[test]
    fn negotiates_only_known_features_from_v3_clients() {
        assert_eq!(negotiate(&hello(2, features::PROBE)), 0);
        assert_eq!(
            negotiate(&hello(3, features::PROBE | 0x8000)),
            features::PROBE
        );
        assert_eq!(negotiate(&hello(3, u32::MAX)), SERVER_FEATURES);
    }

    #[test]
    fn probes_are_capped_and_rate_limited() {
        let mut state = SessionState {
            features: SERVER_FEATURES,
            probe: None,
            last_probe: None,
        };
        let now = Instant::now();
        assert!(!state.start_probe(0, now));
        assert!(state.start_probe(u32::MAX, now));
        assert_eq!(
            state.probe.as_ref().unwrap().remaining,
            MAX_PROBE_BYTES as usize
        );
        state.probe = None;
        assert!(!state.start_probe(1024, now + Duration::from_secs(3)));
        assert!(state.start_probe(1024, now + PROBE_COOLDOWN));
    }
}
