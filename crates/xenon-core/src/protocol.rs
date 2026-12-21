use std::io::{self, Read, Write};

pub const PROTOCOL_VERSION: u16 = 2;
pub const MAX_MESSAGE: usize = 8 * 1024 * 1024;
pub const MAX_CLIENT_MESSAGE: usize = 4096;
pub const MAX_COMBO_KEYS: usize = 8;
pub const DISCOVERY_PROBE: &[u8] = b"XENON-DISCOVER";

pub mod client_type {
    pub const HELLO: u8 = 0x01;
    pub const POINTER: u8 = 0x02;
    pub const SCROLL: u8 = 0x03;
    pub const KEY: u8 = 0x04;
    pub const REQUEST_KEYFRAME: u8 = 0x05;
    pub const PING: u8 = 0x06;
    pub const BYE: u8 = 0x07;
    pub const PAIR_REQUEST: u8 = 0x08;
    pub const PAIR_CONFIRM: u8 = 0x09;
    pub const KEY_COMBO: u8 = 0x0A;
}

pub mod server_type {
    pub const WELCOME: u8 = 0x81;
    pub const REJECT: u8 = 0x82;
    pub const VIDEO_FRAME: u8 = 0x83;
    pub const VIDEO_FORMAT: u8 = 0x84;
    pub const PONG: u8 = 0x85;
    pub const AUDIO_FRAME: u8 = 0x86;
    pub const AUDIO_FORMAT: u8 = 0x87;
    pub const BYE: u8 = 0x88;
    pub const PAIR_REQUIRED: u8 = 0x89;
    pub const PAIR_CHALLENGE: u8 = 0x8A;
    pub const PAIR_CONFIRM: u8 = 0x8B;
}

pub const VIDEO_FLAG_KEYFRAME: u8 = 0x01;
pub const CODEC_H264: u8 = 1;
pub const AUDIO_PCM_S16LE: u8 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum PointerAction {
    Move = 0,
    Down = 1,
    Up = 2,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum MouseButton {
    Left = 0,
    Right = 1,
    Middle = 2,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum RejectReason {
    PairingFailed = 1,
    PairingClosed = 2,
    Busy = 3,
    UnsupportedVersion = 4,
    BadHandshake = 5,
    NotPaired = 6,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Hello {
    pub version: u16,
    pub device_name: String,
    pub screen_width: u16,
    pub screen_height: u16,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ClientMessage {
    Hello(Hello),
    Pointer {
        action: PointerAction,
        button: MouseButton,
        x: f32,
        y: f32,
    },
    /// Wheel units: 120 per notch, positive `dy` scrolls up.
    Scroll {
        dx: i16,
        dy: i16,
        x: f32,
        y: f32,
    },
    Key {
        vk: u16,
        down: bool,
    },
    KeyCombo {
        keys: Vec<u16>,
    },
    RequestKeyframe,
    Ping {
        client_time: u64,
    },
    Bye,
    PairRequest {
        message: Vec<u8>,
    },
    PairConfirm {
        mac: Vec<u8>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum ServerMessage {
    Welcome {
        version: u16,
        codec: u8,
        server_name: String,
    },
    Reject {
        reason: RejectReason,
        message: String,
    },
    VideoFrame {
        pts_us: u64,
        flags: u8,
        data: Vec<u8>,
    },
    VideoFormat {
        width: u16,
        height: u16,
        fps: u8,
    },
    Pong {
        client_time: u64,
        server_time: u64,
    },
    AudioFrame {
        pts_us: u64,
        data: Vec<u8>,
    },
    AudioFormat {
        encoding: u8,
        sample_rate: u32,
        channels: u8,
    },
    Bye {
        reason: String,
    },
    PairRequired {
        digits: u8,
        seconds_left: u32,
    },
    PairChallenge {
        message: Vec<u8>,
    },
    PairConfirm {
        mac: Vec<u8>,
    },
}

#[derive(Debug, PartialEq, Eq)]
pub enum ProtocolError {
    UnknownType(u8),
    Truncated,
    BadValue(&'static str),
}

impl std::fmt::Display for ProtocolError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnknownType(ty) => write!(f, "unknown message type 0x{ty:02x}"),
            Self::Truncated => f.write_str("message is truncated"),
            Self::BadValue(field) => write!(f, "invalid value for {field}"),
        }
    }
}

impl std::error::Error for ProtocolError {}

impl From<ProtocolError> for io::Error {
    fn from(error: ProtocolError) -> Self {
        io::Error::new(io::ErrorKind::InvalidData, error)
    }
}

pub fn read_frame(reader: &mut impl Read) -> io::Result<(u8, Vec<u8>)> {
    read_frame_limited(reader, MAX_MESSAGE)
}

pub fn read_frame_limited(reader: &mut impl Read, max: usize) -> io::Result<(u8, Vec<u8>)> {
    let mut header = [0_u8; 5];
    reader.read_exact(&mut header)?;
    let length = u32::from_be_bytes([header[0], header[1], header[2], header[3]]) as usize;
    if length == 0 || length > max {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("bad message length {length}"),
        ));
    }
    let mut payload = vec![0_u8; length - 1];
    reader.read_exact(&mut payload)?;
    Ok((header[4], payload))
}

pub struct FrameReader {
    buffer: Vec<u8>,
    max: usize,
}

impl FrameReader {
    pub fn new(max: usize) -> Self {
        Self {
            buffer: Vec::new(),
            max,
        }
    }

    pub fn push(&mut self, bytes: &[u8]) {
        self.buffer.extend_from_slice(bytes);
    }

    pub fn next_frame(&mut self) -> Result<Option<(u8, Vec<u8>)>, ProtocolError> {
        if self.buffer.len() < 5 {
            return Ok(None);
        }
        let length = u32::from_be_bytes(self.buffer[..4].try_into().unwrap()) as usize;
        if length == 0 || length > self.max {
            return Err(ProtocolError::BadValue("message length"));
        }
        if self.buffer.len() < 4 + length {
            return Ok(None);
        }
        let ty = self.buffer[4];
        let payload = self.buffer[5..4 + length].to_vec();
        self.buffer.drain(..4 + length);
        Ok(Some((ty, payload)))
    }
}

pub fn write_frame(writer: &mut impl Write, ty: u8, payload: &[u8]) -> io::Result<()> {
    let length = u32::try_from(payload.len() + 1)
        .ok()
        .filter(|length| *length as usize <= MAX_MESSAGE)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "message too large"))?;
    let mut header = [0_u8; 5];
    header[..4].copy_from_slice(&length.to_be_bytes());
    header[4] = ty;
    writer.write_all(&header)?;
    writer.write_all(payload)
}

#[derive(Default)]
struct Out(Vec<u8>);

impl Out {
    fn u8(&mut self, value: u8) -> &mut Self {
        self.0.push(value);
        self
    }
    fn u16(&mut self, value: u16) -> &mut Self {
        self.0.extend_from_slice(&value.to_be_bytes());
        self
    }
    fn i16(&mut self, value: i16) -> &mut Self {
        self.0.extend_from_slice(&value.to_be_bytes());
        self
    }
    fn u32(&mut self, value: u32) -> &mut Self {
        self.0.extend_from_slice(&value.to_be_bytes());
        self
    }
    fn u64(&mut self, value: u64) -> &mut Self {
        self.0.extend_from_slice(&value.to_be_bytes());
        self
    }
    fn f32(&mut self, value: f32) -> &mut Self {
        self.0.extend_from_slice(&value.to_be_bytes());
        self
    }
    fn str(&mut self, value: &str) -> &mut Self {
        let bytes = value.as_bytes();
        let length = bytes.len().min(u16::MAX as usize);
        self.u16(length as u16);
        self.0.extend_from_slice(&bytes[..length]);
        self
    }
    fn bytes(&mut self, value: &[u8]) -> &mut Self {
        self.0.extend_from_slice(value);
        self
    }
    fn bytes16(&mut self, value: &[u8]) -> &mut Self {
        let length = value.len().min(u16::MAX as usize);
        self.u16(length as u16);
        self.0.extend_from_slice(&value[..length]);
        self
    }
}

struct In<'a>(&'a [u8]);

impl<'a> In<'a> {
    fn take(&mut self, count: usize) -> Result<&'a [u8], ProtocolError> {
        if self.0.len() < count {
            return Err(ProtocolError::Truncated);
        }
        let (head, rest) = self.0.split_at(count);
        self.0 = rest;
        Ok(head)
    }
    fn u8(&mut self) -> Result<u8, ProtocolError> {
        Ok(self.take(1)?[0])
    }
    fn u16(&mut self) -> Result<u16, ProtocolError> {
        Ok(u16::from_be_bytes(self.take(2)?.try_into().unwrap()))
    }
    fn i16(&mut self) -> Result<i16, ProtocolError> {
        Ok(i16::from_be_bytes(self.take(2)?.try_into().unwrap()))
    }
    fn u32(&mut self) -> Result<u32, ProtocolError> {
        Ok(u32::from_be_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn u64(&mut self) -> Result<u64, ProtocolError> {
        Ok(u64::from_be_bytes(self.take(8)?.try_into().unwrap()))
    }
    fn f32(&mut self) -> Result<f32, ProtocolError> {
        let value = f32::from_be_bytes(self.take(4)?.try_into().unwrap());
        if value.is_finite() {
            Ok(value)
        } else {
            Err(ProtocolError::BadValue("float"))
        }
    }
    fn str(&mut self) -> Result<String, ProtocolError> {
        let length = self.u16()? as usize;
        String::from_utf8(self.take(length)?.to_vec()).map_err(|_| ProtocolError::BadValue("utf-8"))
    }
    fn bytes16(&mut self) -> Result<Vec<u8>, ProtocolError> {
        let length = self.u16()? as usize;
        Ok(self.take(length)?.to_vec())
    }
    fn rest(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.0).to_vec()
    }
}

fn pointer_action(value: u8) -> Result<PointerAction, ProtocolError> {
    match value {
        0 => Ok(PointerAction::Move),
        1 => Ok(PointerAction::Down),
        2 => Ok(PointerAction::Up),
        _ => Err(ProtocolError::BadValue("pointer action")),
    }
}

fn mouse_button(value: u8) -> Result<MouseButton, ProtocolError> {
    match value {
        0 => Ok(MouseButton::Left),
        1 => Ok(MouseButton::Right),
        2 => Ok(MouseButton::Middle),
        _ => Err(ProtocolError::BadValue("mouse button")),
    }
}

fn reject_reason(value: u8) -> Result<RejectReason, ProtocolError> {
    match value {
        1 => Ok(RejectReason::PairingFailed),
        2 => Ok(RejectReason::PairingClosed),
        3 => Ok(RejectReason::Busy),
        4 => Ok(RejectReason::UnsupportedVersion),
        5 => Ok(RejectReason::BadHandshake),
        6 => Ok(RejectReason::NotPaired),
        _ => Err(ProtocolError::BadValue("reject reason")),
    }
}

impl ClientMessage {
    pub fn decode(ty: u8, payload: &[u8]) -> Result<Self, ProtocolError> {
        use client_type::*;
        let mut input = In(payload);
        Ok(match ty {
            HELLO => Self::Hello(Hello {
                version: input.u16()?,
                device_name: input.str()?,
                screen_width: input.u16()?,
                screen_height: input.u16()?,
            }),
            POINTER => Self::Pointer {
                action: pointer_action(input.u8()?)?,
                button: mouse_button(input.u8()?)?,
                x: input.f32()?,
                y: input.f32()?,
            },
            SCROLL => Self::Scroll {
                dx: input.i16()?,
                dy: input.i16()?,
                x: input.f32()?,
                y: input.f32()?,
            },
            KEY => Self::Key {
                vk: input.u16()?,
                down: input.u8()? != 0,
            },
            KEY_COMBO => {
                let count = usize::from(input.u8()?);
                if !(1..=MAX_COMBO_KEYS).contains(&count) {
                    return Err(ProtocolError::BadValue("key count"));
                }
                Self::KeyCombo {
                    keys: (0..count).map(|_| input.u16()).collect::<Result<_, _>>()?,
                }
            }
            REQUEST_KEYFRAME => Self::RequestKeyframe,
            PING => Self::Ping {
                client_time: input.u64()?,
            },
            BYE => Self::Bye,
            PAIR_REQUEST => Self::PairRequest {
                message: input.bytes16()?,
            },
            PAIR_CONFIRM => Self::PairConfirm {
                mac: input.bytes16()?,
            },
            other => return Err(ProtocolError::UnknownType(other)),
        })
    }

    pub fn encode(&self) -> (u8, Vec<u8>) {
        use client_type::*;
        let mut out = Out::default();
        let ty = match self {
            Self::Hello(hello) => {
                out.u16(hello.version)
                    .str(&hello.device_name)
                    .u16(hello.screen_width)
                    .u16(hello.screen_height);
                HELLO
            }
            Self::Pointer {
                action,
                button,
                x,
                y,
            } => {
                out.u8(*action as u8).u8(*button as u8).f32(*x).f32(*y);
                POINTER
            }
            Self::Scroll { dx, dy, x, y } => {
                out.i16(*dx).i16(*dy).f32(*x).f32(*y);
                SCROLL
            }
            Self::Key { vk, down } => {
                out.u16(*vk).u8(u8::from(*down));
                KEY
            }
            Self::KeyCombo { keys } => {
                let keys = &keys[..keys.len().min(MAX_COMBO_KEYS)];
                out.u8(keys.len() as u8);
                keys.iter().for_each(|key| {
                    out.u16(*key);
                });
                KEY_COMBO
            }
            Self::RequestKeyframe => REQUEST_KEYFRAME,
            Self::Ping { client_time } => {
                out.u64(*client_time);
                PING
            }
            Self::Bye => BYE,
            Self::PairRequest { message } => {
                out.bytes16(message);
                PAIR_REQUEST
            }
            Self::PairConfirm { mac } => {
                out.bytes16(mac);
                PAIR_CONFIRM
            }
        };
        (ty, out.0)
    }
}

impl ServerMessage {
    pub fn encode(&self) -> (u8, Vec<u8>) {
        use server_type::*;
        let mut out = Out::default();
        let ty = match self {
            Self::Welcome {
                version,
                codec,
                server_name,
            } => {
                out.u16(*version).u8(*codec).str(server_name);
                WELCOME
            }
            Self::Reject { reason, message } => {
                out.u8(*reason as u8).str(message);
                REJECT
            }
            Self::VideoFrame {
                pts_us,
                flags,
                data,
            } => {
                out.0.reserve(9 + data.len());
                out.u64(*pts_us).u8(*flags).bytes(data);
                VIDEO_FRAME
            }
            Self::VideoFormat { width, height, fps } => {
                out.u16(*width).u16(*height).u8(*fps);
                VIDEO_FORMAT
            }
            Self::Pong {
                client_time,
                server_time,
            } => {
                out.u64(*client_time).u64(*server_time);
                PONG
            }
            Self::AudioFrame { pts_us, data } => {
                out.0.reserve(8 + data.len());
                out.u64(*pts_us).bytes(data);
                AUDIO_FRAME
            }
            Self::AudioFormat {
                encoding,
                sample_rate,
                channels,
            } => {
                out.u8(*encoding).u32(*sample_rate).u8(*channels);
                AUDIO_FORMAT
            }
            Self::Bye { reason } => {
                out.str(reason);
                BYE
            }
            Self::PairRequired {
                digits,
                seconds_left,
            } => {
                out.u8(*digits).u32(*seconds_left);
                PAIR_REQUIRED
            }
            Self::PairChallenge { message } => {
                out.bytes16(message);
                PAIR_CHALLENGE
            }
            Self::PairConfirm { mac } => {
                out.bytes16(mac);
                PAIR_CONFIRM
            }
        };
        (ty, out.0)
    }

    pub fn decode(ty: u8, payload: &[u8]) -> Result<Self, ProtocolError> {
        use server_type::*;
        let mut input = In(payload);
        Ok(match ty {
            WELCOME => Self::Welcome {
                version: input.u16()?,
                codec: input.u8()?,
                server_name: input.str()?,
            },
            REJECT => Self::Reject {
                reason: reject_reason(input.u8()?)?,
                message: input.str()?,
            },
            VIDEO_FRAME => Self::VideoFrame {
                pts_us: input.u64()?,
                flags: input.u8()?,
                data: input.rest(),
            },
            VIDEO_FORMAT => Self::VideoFormat {
                width: input.u16()?,
                height: input.u16()?,
                fps: input.u8()?,
            },
            PONG => Self::Pong {
                client_time: input.u64()?,
                server_time: input.u64()?,
            },
            AUDIO_FRAME => Self::AudioFrame {
                pts_us: input.u64()?,
                data: input.rest(),
            },
            AUDIO_FORMAT => Self::AudioFormat {
                encoding: input.u8()?,
                sample_rate: input.u32()?,
                channels: input.u8()?,
            },
            BYE => Self::Bye {
                reason: input.str()?,
            },
            PAIR_REQUIRED => Self::PairRequired {
                digits: input.u8()?,
                seconds_left: input.u32()?,
            },
            PAIR_CHALLENGE => Self::PairChallenge {
                message: input.bytes16()?,
            },
            PAIR_CONFIRM => Self::PairConfirm {
                mac: input.bytes16()?,
            },
            other => return Err(ProtocolError::UnknownType(other)),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round_trip_client(message: ClientMessage) {
        let (ty, payload) = message.encode();
        let mut wire = Vec::new();
        write_frame(&mut wire, ty, &payload).unwrap();
        let (ty, payload) = read_frame(&mut wire.as_slice()).unwrap();
        assert_eq!(ClientMessage::decode(ty, &payload).unwrap(), message);
    }

    #[test]
    fn client_messages_round_trip() {
        round_trip_client(ClientMessage::Hello(Hello {
            version: PROTOCOL_VERSION,
            device_name: "Pixel 8".into(),
            screen_width: 2400,
            screen_height: 1080,
        }));
        round_trip_client(ClientMessage::Pointer {
            action: PointerAction::Down,
            button: MouseButton::Right,
            x: 0.25,
            y: 0.75,
        });
        round_trip_client(ClientMessage::Scroll {
            dx: 0,
            dy: -240,
            x: 0.5,
            y: 0.5,
        });
        round_trip_client(ClientMessage::Key {
            vk: 0x0D,
            down: true,
        });
        round_trip_client(ClientMessage::KeyCombo {
            keys: vec![0x11, 0x10, 0x1B],
        });
        for count in [0_u8, 9] {
            let mut payload = vec![count];
            payload.resize(1 + 2 * usize::from(count), 0);
            assert!(ClientMessage::decode(client_type::KEY_COMBO, &payload).is_err());
        }
        round_trip_client(ClientMessage::RequestKeyframe);
        round_trip_client(ClientMessage::Ping { client_time: 42 });
        round_trip_client(ClientMessage::Bye);
        round_trip_client(ClientMessage::PairRequest {
            message: vec![1; 33],
        });
        round_trip_client(ClientMessage::PairConfirm { mac: vec![2; 32] });
    }

    #[test]
    fn server_messages_round_trip() {
        for message in [
            ServerMessage::Welcome {
                version: 1,
                codec: CODEC_H264,
                server_name: "DESKTOP".into(),
            },
            ServerMessage::Reject {
                reason: RejectReason::PairingFailed,
                message: "nope".into(),
            },
            ServerMessage::VideoFrame {
                pts_us: 1000,
                flags: VIDEO_FLAG_KEYFRAME,
                data: vec![0, 0, 0, 1, 0x65, 1, 2],
            },
            ServerMessage::VideoFormat {
                width: 1280,
                height: 720,
                fps: 60,
            },
            ServerMessage::Pong {
                client_time: 1,
                server_time: 2,
            },
            ServerMessage::AudioFrame {
                pts_us: 5,
                data: vec![1, 2, 3, 4],
            },
            ServerMessage::AudioFormat {
                encoding: AUDIO_PCM_S16LE,
                sample_rate: 48_000,
                channels: 2,
            },
            ServerMessage::Bye {
                reason: "stopped".into(),
            },
            ServerMessage::PairRequired {
                digits: 6,
                seconds_left: 90,
            },
            ServerMessage::PairChallenge {
                message: vec![3; 33],
            },
            ServerMessage::PairConfirm { mac: vec![4; 32] },
        ] {
            let (ty, payload) = message.encode();
            assert_eq!(ServerMessage::decode(ty, &payload).unwrap(), message);
        }
    }

    #[test]
    fn frame_reader_handles_split_and_joined_frames() {
        let mut wire = Vec::new();
        for message in [ClientMessage::Ping { client_time: 1 }, ClientMessage::Bye] {
            let (ty, payload) = message.encode();
            write_frame(&mut wire, ty, &payload).unwrap();
        }
        let mut reader = FrameReader::new(MAX_CLIENT_MESSAGE);
        reader.push(&wire[..3]);
        assert_eq!(reader.next_frame(), Ok(None));
        reader.push(&wire[3..]);
        let (ty, payload) = reader.next_frame().unwrap().unwrap();
        assert_eq!(
            ClientMessage::decode(ty, &payload).unwrap(),
            ClientMessage::Ping { client_time: 1 }
        );
        assert_eq!(reader.next_frame().unwrap().unwrap().0, client_type::BYE);
        assert_eq!(reader.next_frame(), Ok(None));

        let mut hostile = FrameReader::new(MAX_CLIENT_MESSAGE);
        hostile.push(&(MAX_CLIENT_MESSAGE as u32 + 1).to_be_bytes());
        hostile.push(&[1]);
        assert!(hostile.next_frame().is_err());
    }

    #[test]
    fn rejects_bad_input() {
        assert_eq!(
            ClientMessage::decode(client_type::POINTER, &[9, 0, 0, 0, 0, 0, 0, 0, 0, 0]),
            Err(ProtocolError::BadValue("pointer action"))
        );
        assert_eq!(
            ClientMessage::decode(client_type::KEY, &[0]),
            Err(ProtocolError::Truncated)
        );
        assert_eq!(
            ClientMessage::decode(0x7f, &[]),
            Err(ProtocolError::UnknownType(0x7f))
        );
        let nan = f32::NAN.to_be_bytes();
        let mut payload = vec![0, 0];
        payload.extend_from_slice(&nan);
        payload.extend_from_slice(&nan);
        assert!(ClientMessage::decode(client_type::POINTER, &payload).is_err());

        let huge = ((MAX_MESSAGE + 1) as u32).to_be_bytes();
        let wire = [huge[0], huge[1], huge[2], huge[3], 1];
        assert!(read_frame(&mut wire.as_slice()).is_err());
    }
}
