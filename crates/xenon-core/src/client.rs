use crate::pairing::ClientPairing;
use crate::protocol::{self, ClientMessage, Hello, RejectReason, ServerMessage};
use crate::store::Identity;
use crate::tls;
use rustls::pki_types::ServerName;
use rustls::{ClientConnection, StreamOwned};
use std::io::{self, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

#[derive(Debug)]
pub enum ClientError {
    Io(io::Error),
    Rejected(RejectReason, String),
    EngineNotAuthenticated,
    NoPin,
    Protocol(String),
}

impl From<io::Error> for ClientError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl std::fmt::Display for ClientError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}

pub struct Session {
    tls: StreamOwned<ClientConnection, TcpStream>,
    pub engine_fingerprint: String,
    pub server_name: String,
    pub features: u32,
}

pub struct ConnectOptions<'a> {
    pub address: SocketAddr,
    pub identity: &'a Identity,
    pub pinned_engine: Option<String>,
    pub device_name: String,
    pub screen: (u16, u16),
    pub timeout: Duration,
    pub version: u16,
    pub features: u32,
}

impl Session {
    pub fn connect(
        options: ConnectOptions<'_>,
        ask_pin: impl FnOnce(u8) -> Option<String>,
    ) -> Result<Self, ClientError> {
        let config = tls::client_config(options.identity, options.pinned_engine.clone())
            .map_err(ClientError::Protocol)?;
        let name = ServerName::try_from(tls::SERVER_NAME).expect("valid server name");
        let connection = ClientConnection::new(config, name)
            .map_err(|error| ClientError::Protocol(error.to_string()))?;
        let socket = TcpStream::connect_timeout(&options.address, options.timeout)?;
        socket.set_nodelay(true)?;
        socket.set_read_timeout(Some(options.timeout))?;
        socket.set_write_timeout(Some(options.timeout))?;
        let mut tls = StreamOwned::new(connection, socket);
        while tls.conn.is_handshaking() {
            tls.conn.complete_io(&mut tls.sock)?;
        }
        let engine_fingerprint = tls::peer_fingerprint(tls.conn.peer_certificates())
            .ok_or(ClientError::EngineNotAuthenticated)?;
        let mut session = Self {
            tls,
            engine_fingerprint,
            server_name: String::new(),
            features: 0,
        };
        session.send(&ClientMessage::Hello(Hello {
            version: options.version,
            device_name: options.device_name,
            screen_width: options.screen.0,
            screen_height: options.screen.1,
            features: options.features,
        }))?;
        match session.receive()? {
            ServerMessage::Welcome {
                server_name,
                features,
                ..
            } => {
                // Without a pin, only PIN pairing can prove who the engine is.
                if options.pinned_engine.is_none() {
                    return Err(ClientError::EngineNotAuthenticated);
                }
                session.server_name = server_name;
                session.features = features;
                Ok(session)
            }
            ServerMessage::Reject { reason, message } => {
                Err(ClientError::Rejected(reason, message))
            }
            ServerMessage::PairRequired { digits, .. } => {
                session.pair(&options.identity.fingerprint, ask_pin, digits)?;
                session.finish_after_pairing()
            }
            other => Err(ClientError::Protocol(format!("unexpected {other:?}"))),
        }
    }

    fn pair(
        &mut self,
        own_fingerprint: &str,
        ask_pin: impl FnOnce(u8) -> Option<String>,
        digits: u8,
    ) -> Result<(), ClientError> {
        let pin = ask_pin(digits).ok_or(ClientError::NoPin)?;
        let pairing = ClientPairing::start(&pin);
        self.send(&ClientMessage::PairRequest {
            message: pairing.message().to_vec(),
        })?;
        let msg_b = match self.receive()? {
            ServerMessage::PairChallenge { message } => message,
            ServerMessage::Reject { reason, message } => {
                return Err(ClientError::Rejected(reason, message));
            }
            other => return Err(ClientError::Protocol(format!("unexpected {other:?}"))),
        };
        let keys = pairing
            .finish(&msg_b, &self.engine_fingerprint, own_fingerprint)
            .ok_or(ClientError::EngineNotAuthenticated)?;
        self.send(&ClientMessage::PairConfirm {
            mac: keys.client_mac(),
        })?;
        match self.receive()? {
            ServerMessage::PairConfirm { mac } if keys.verify_server(&mac) => Ok(()),
            ServerMessage::PairConfirm { .. } => Err(ClientError::EngineNotAuthenticated),
            ServerMessage::Reject { reason, message } => {
                Err(ClientError::Rejected(reason, message))
            }
            other => Err(ClientError::Protocol(format!("unexpected {other:?}"))),
        }
    }

    fn finish_after_pairing(mut self) -> Result<Self, ClientError> {
        match self.receive()? {
            ServerMessage::Welcome {
                server_name,
                features,
                ..
            } => {
                self.server_name = server_name;
                self.features = features;
                Ok(self)
            }
            ServerMessage::Reject { reason, message } => {
                Err(ClientError::Rejected(reason, message))
            }
            other => Err(ClientError::Protocol(format!("unexpected {other:?}"))),
        }
    }

    pub fn send(&mut self, message: &ClientMessage) -> io::Result<()> {
        let (ty, payload) = message.encode();
        protocol::write_frame(&mut self.tls, ty, &payload)?;
        self.tls.flush()
    }

    pub fn receive(&mut self) -> io::Result<ServerMessage> {
        let (ty, payload) = protocol::read_frame(&mut self.tls)?;
        Ok(ServerMessage::decode(ty, &payload)?)
    }

    pub fn set_timeout(&mut self, timeout: Duration) -> io::Result<()> {
        self.tls.sock.set_read_timeout(Some(timeout))
    }
}
