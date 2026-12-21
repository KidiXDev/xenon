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
        features: features::STREAM_SETTINGS | features::PROBE,
    }));
    round_trip_client(ClientMessage::Hello(Hello {
        version: 2,
        device_name: "Old phone".into(),
        screen_width: 1920,
        screen_height: 1080,
        features: 0,
    }));
    round_trip_client(ClientMessage::StreamSettings(StreamSettings {
        max_width: 1280,
        max_height: 720,
        fps: 30,
        bitrate_kbps: 8_000,
        adaptive: true,
    }));
    round_trip_client(ClientMessage::StreamSettings(StreamSettings::default()));
    round_trip_client(ClientMessage::Probe { bytes: 8 << 20 });
    round_trip_client(ClientMessage::Text {
        text: "名前は ユキ".into(),
    });
    round_trip_client(ClientMessage::AppRequest {
        id: 7,
        body: br#"{"method":"library.list"}"#.to_vec(),
    });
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
            version: 2,
            codec: CODEC_H264,
            server_name: "DESKTOP".into(),
            features: 0,
        },
        ServerMessage::Welcome {
            version: 3,
            codec: CODEC_H264,
            server_name: "DESKTOP".into(),
            features: features::PROBE,
        },
        ServerMessage::ProbeData {
            data: vec![0; 1024],
        },
        ServerMessage::ProbeDone {
            bytes_sent: 1 << 20,
            engine_micros: 123,
        },
        ServerMessage::AppReply {
            id: 7,
            more: true,
            chunk: b"{\"items\":".to_vec(),
        },
        ServerMessage::AppReply {
            id: 7,
            more: false,
            chunk: Vec::new(),
        },
        ServerMessage::AppEvent {
            body: br#"{"event":"game-session"}"#.to_vec(),
        },
        ServerMessage::StreamActive { active: true },
        ServerMessage::StreamActive { active: false },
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

#[test]
fn version_2_hello_has_no_features_on_the_wire() {
    let hello = Hello {
        version: 2,
        device_name: "a".into(),
        screen_width: 1,
        screen_height: 1,
        features: features::PROBE,
    };
    let (ty, payload) = ClientMessage::Hello(hello).encode();
    assert_eq!(payload.len(), 2 + 3 + 2 + 2);
    match ClientMessage::decode(ty, &payload).unwrap() {
        ClientMessage::Hello(hello) => assert_eq!(hello.features, 0),
        other => panic!("expected hello, got {other:?}"),
    }
}
