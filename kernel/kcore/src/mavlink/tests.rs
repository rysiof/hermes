use super::*;
use crate::testutil::Rng;
use std::vec::Vec;

// Frames made by pymavlink 2.4.50, an implementation that shares nothing with this one, from the values in
// the comment above each, with system 1 and component 1 and sequence numbers counting up from 0 unless said.
// It was installed for the purpose and isn't needed to build or test anything here.

// HEARTBEAT: type 2, autopilot 3, base_mode 0x81, custom_mode 0x10004, system_status 4, mavlink_version 3.
const HEARTBEAT: &[u8] = &[
    0xfd, 0x09, 0x00, 0x00, 0x00, 0x01, 0x01, 0x00, 0x00, 0x00, 0x04, 0x00, 0x01, 0x00, 0x02, 0x03, 0x81, 0x04, 0x03,
    0xbc, 0xd7,
];
// SYS_STATUS: sensors 0x21, 0x21, 0x20, load 500, 11800 mV, 1234 cA, 77 %, drops 0, errors_comm 3, the rest
// and the three extensions 0, so they're cut off.
const SYS_STATUS: &[u8] = &[
    0xfd, 0x1f, 0x00, 0x00, 0x01, 0x01, 0x01, 0x01, 0x00, 0x00, 0x21, 0x00, 0x00, 0x00, 0x21, 0x00, 0x00, 0x00, 0x20,
    0x00, 0x00, 0x00, 0xf4, 0x01, 0x18, 0x2e, 0xd2, 0x04, 0x00, 0x00, 0x03, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x4d, 0x80, 0x45,
];
// ATTITUDE: 123456 ms, 0.5, -0.25, 3.0, 0.01, -0.02, 0.0.
const ATTITUDE: &[u8] = &[
    0xfd, 0x18, 0x00, 0x00, 0x02, 0x01, 0x01, 0x1e, 0x00, 0x00, 0x40, 0xe2, 0x01, 0x00, 0x00, 0x00, 0x00, 0x3f, 0x00,
    0x00, 0x80, 0xbe, 0x00, 0x00, 0x40, 0x40, 0x0a, 0xd7, 0x23, 0x3c, 0x0a, 0xd7, 0xa3, 0xbc, 0xca, 0xf5,
];
// GLOBAL_POSITION_INT: 123456 ms, 47.397742 N, 8.545594 E, 488 m, 10 m up, vx -12, vy 34, vz -5, 270 degrees.
const GLOBAL_POSITION_INT: &[u8] = &[
    0xfd, 0x1c, 0x00, 0x00, 0x03, 0x01, 0x01, 0x21, 0x00, 0x00, 0x40, 0xe2, 0x01, 0x00, 0x4c, 0x52, 0x40, 0x1c, 0x44,
    0xf4, 0x17, 0x05, 0x40, 0x72, 0x07, 0x00, 0x10, 0x27, 0x00, 0x00, 0xf4, 0xff, 0x22, 0x00, 0xfb, 0xff, 0x78, 0x69,
    0xe5, 0x10,
];
// RC_CHANNELS: 1000 ms, 8 channels 1500 1500 1000 1500 2000 1000 1000 1000, the other ten 0, rssi 0.
const RC_CHANNELS: &[u8] = &[
    0xfd, 0x29, 0x00, 0x00, 0x04, 0x01, 0x01, 0x41, 0x00, 0x00, 0xe8, 0x03, 0x00, 0x00, 0xdc, 0x05, 0xdc, 0x05, 0xe8,
    0x03, 0xdc, 0x05, 0xd0, 0x07, 0xe8, 0x03, 0xe8, 0x03, 0xe8, 0x03, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x08, 0xb1, 0x51,
];
// COMMAND_LONG: to 1/1, MAV_CMD_REQUEST_MESSAGE (512) for message 33, confirmation 0.
const COMMAND_LONG: &[u8] = &[
    0xfd, 0x20, 0x00, 0x00, 0x05, 0x01, 0x01, 0x4c, 0x00, 0x00, 0x00, 0x00, 0x04, 0x42, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x02, 0x01, 0x01, 0xfe, 0xe8,
];
// COMMAND_ACK: 512, accepted, and every extension 0: two bytes of payload, less than version 1's three.
const COMMAND_ACK: &[u8] = &[
    0xfd, 0x02, 0x00, 0x00, 0x06, 0x01, 0x01, 0x4d, 0x00, 0x00, 0x00, 0x02, 0xae, 0x5f,
];
// COMMAND_ACK: 400, in progress (5), progress 42, result_param2 -7, to 255/190.
const COMMAND_ACK_EXTENDED: &[u8] = &[
    0xfd, 0x0a, 0x00, 0x00, 0x07, 0x01, 0x01, 0x4d, 0x00, 0x00, 0x90, 0x01, 0x05, 0x2a, 0xf9, 0xff, 0xff, 0xff, 0xff,
    0xbe, 0xb6, 0xda,
];
// PARAM_VALUE: "RATE_RLL_P", 0.15, MAV_PARAM_TYPE_REAL32 (9), count 3, index 1.
const PARAM_VALUE: &[u8] = &[
    0xfd, 0x19, 0x00, 0x00, 0x08, 0x01, 0x01, 0x16, 0x00, 0x00, 0x9a, 0x99, 0x19, 0x3e, 0x03, 0x00, 0x01, 0x00, 0x52,
    0x41, 0x54, 0x45, 0x5f, 0x52, 0x4c, 0x4c, 0x5f, 0x50, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x09, 0xea, 0xcf,
];
// PARAM_SET: to 1/1, "RATE_RLL_P", 0.2, type 9.
const PARAM_SET: &[u8] = &[
    0xfd, 0x17, 0x00, 0x00, 0x09, 0x01, 0x01, 0x17, 0x00, 0x00, 0xcd, 0xcc, 0x4c, 0x3e, 0x01, 0x01, 0x52, 0x41, 0x54,
    0x45, 0x5f, 0x52, 0x4c, 0x4c, 0x5f, 0x50, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x09, 0x2b, 0x3c,
];
// PARAM_REQUEST_READ: to 1/1, no name, index 2.
const PARAM_REQUEST_READ: &[u8] = &[
    0xfd, 0x04, 0x00, 0x00, 0x0a, 0x01, 0x01, 0x14, 0x00, 0x00, 0x02, 0x00, 0x01, 0x01, 0xef, 0x78,
];
// PARAM_REQUEST_LIST: to 1/0, so the payload's one byte.
const PARAM_REQUEST_LIST: &[u8] = &[
    0xfd, 0x01, 0x00, 0x00, 0x0b, 0x01, 0x01, 0x15, 0x00, 0x00, 0x01, 0x9a, 0x7e,
];
// Version 1, from 255/190 at sequence 200: HEARTBEAT of a ground station, type 6, autopilot 8, status 4.
const HEARTBEAT_V1: &[u8] = &[
    0xfe, 0x09, 0xc8, 0xff, 0xbe, 0x00, 0x00, 0x00, 0x00, 0x00, 0x06, 0x08, 0x00, 0x04, 0x03, 0x9b, 0x0b,
];
// The same HEARTBEAT in version 2 at sequence 42, signed with the key 0, 1, ... 31, link 7, timestamp
// 0x010203040506.
const SIGNED_HEARTBEAT: &[u8] = &[
    0xfd, 0x09, 0x01, 0x00, 0x2a, 0xff, 0xbe, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x06, 0x08, 0x00, 0x04, 0x03,
    0x2e, 0xbf, 0x07, 0x06, 0x05, 0x04, 0x03, 0x02, 0x01, 0x1e, 0x06, 0x40, 0xca, 0x9b, 0xac,
];

const VECTORS: &[&[u8]] = &[
    HEARTBEAT,
    SYS_STATUS,
    ATTITUDE,
    GLOBAL_POSITION_INT,
    RC_CHANNELS,
    COMMAND_LONG,
    COMMAND_ACK,
    COMMAND_ACK_EXTENDED,
    PARAM_VALUE,
    PARAM_SET,
    PARAM_REQUEST_READ,
    PARAM_REQUEST_LIST,
];

fn key() -> [u8; 32] {
    core::array::from_fn(|i| i as u8)
}

fn param_id(name: &str) -> [u8; 16] {
    let mut id = [0; 16];
    id[..name.len()].copy_from_slice(name.as_bytes());
    id
}

/// A frame's bytes and message, or why there wasn't one.
type Event = Result<(Vec<u8>, Option<MavMessage>), FrameError>;

/// Everything a parser makes of `data`: the frames as owned bytes and messages, and the refusals.
fn parse_all(parser: &mut Parser, data: &[u8]) -> Vec<Event> {
    let mut out = Vec::new();
    parser.feed(data, |event| {
        out.push(event.map(|frame| (frame.bytes.to_vec(), frame.message())))
    });
    out
}

fn only_message(data: &[u8]) -> MavMessage {
    let events = parse_all(&mut Parser::new(), data);
    assert_eq!(events.len(), 1, "{events:?}");
    let (bytes, message) = events[0].clone().unwrap();
    assert_eq!(bytes, data);
    message.unwrap()
}

#[test]
fn crc_is_mcrf4xx() {
    // The catalogue's check value for CRC-16/MCRF4XX.
    assert_eq!(crc(b"123456789"), 0x6f91);
}

#[test]
fn what_pymavlink_sent_is_read_as_it_meant() {
    assert_eq!(
        only_message(HEARTBEAT),
        MavMessage::Heartbeat(Heartbeat {
            custom_mode: 0x10004,
            mav_type: 2,
            autopilot: 3,
            base_mode: 0x81,
            system_status: 4,
            mavlink_version: 3,
        })
    );
    let MavMessage::SysStatus(status) = only_message(SYS_STATUS) else {
        panic!()
    };
    assert_eq!(
        (
            status.onboard_control_sensors_present,
            status.load,
            status.voltage_battery,
            status.current_battery
        ),
        (0x21, 500, 11800, 1234)
    );
    assert_eq!(
        (
            status.battery_remaining,
            status.errors_comm,
            status.onboard_control_sensors_health_extended
        ),
        (77, 3, 0)
    );
    assert_eq!(
        only_message(ATTITUDE),
        MavMessage::Attitude(Attitude {
            time_boot_ms: 123456,
            roll: 0.5,
            pitch: -0.25,
            yaw: 3.0,
            rollspeed: 0.01,
            pitchspeed: -0.02,
            yawspeed: 0.0,
        })
    );
    assert_eq!(
        only_message(GLOBAL_POSITION_INT),
        MavMessage::GlobalPositionInt(GlobalPositionInt {
            time_boot_ms: 123456,
            lat: 473977420,
            lon: 85455940,
            alt: 488000,
            relative_alt: 10000,
            vx: -12,
            vy: 34,
            vz: -5,
            hdg: 27000,
        })
    );
    let MavMessage::RcChannels(rc) = only_message(RC_CHANNELS) else {
        panic!()
    };
    assert_eq!(
        (
            rc.chancount,
            rc.chan1_raw,
            rc.chan3_raw,
            rc.chan5_raw,
            rc.chan9_raw,
            rc.rssi
        ),
        (8, 1500, 1000, 2000, 0, 0)
    );
    let MavMessage::CommandLong(command) = only_message(COMMAND_LONG) else {
        panic!()
    };
    assert_eq!((command.command, command.param1, command.target_system), (512, 33.0, 1));
    let MavMessage::ParamValue(value) = only_message(PARAM_VALUE) else {
        panic!()
    };
    assert_eq!(
        (value.param_id, value.param_value, value.param_count, value.param_index),
        (param_id("RATE_RLL_P"), 0.15, 3, 1)
    );
    let MavMessage::ParamSet(set) = only_message(PARAM_SET) else {
        panic!()
    };
    assert_eq!(
        (set.param_id, set.param_value, set.param_type),
        (param_id("RATE_RLL_P"), 0.2, 9)
    );
    let MavMessage::ParamRequestRead(read) = only_message(PARAM_REQUEST_READ) else {
        panic!()
    };
    assert_eq!((read.param_index, read.param_id), (2, [0; 16]));
}

#[test]
fn what_was_cut_short_or_never_sent_is_zero() {
    // Two bytes of COMMAND_ACK: its result, the third of version 1's bytes, was cut off as a zero.
    assert_eq!(
        only_message(COMMAND_ACK),
        MavMessage::CommandAck(CommandAck {
            command: 512,
            ..Default::default()
        })
    );
    assert_eq!(
        only_message(COMMAND_ACK_EXTENDED),
        MavMessage::CommandAck(CommandAck {
            command: 400,
            result: 5,
            progress: 42,
            result_param2: -7,
            target_system: 255,
            target_component: 190,
        })
    );
    assert_eq!(
        only_message(PARAM_REQUEST_LIST),
        MavMessage::ParamRequestList(ParamRequestList {
            target_system: 1,
            target_component: 0,
        })
    );
    // What's left over in the buffer from a longer frame before mustn't show through a short one.
    let mut parser = Parser::new();
    let events = parse_all(&mut parser, &[COMMAND_ACK_EXTENDED, COMMAND_ACK].concat());
    assert_eq!(events.len(), 2);
    let Ok((_, Some(MavMessage::CommandAck(ack)))) = &events[1] else {
        panic!()
    };
    assert_eq!((ack.progress, ack.result_param2, ack.target_system), (0, 0, 0));
}

#[test]
fn what_this_sends_is_what_pymavlink_did_byte_for_byte() {
    let mut me = Sender::new(1, 1);
    let mut out = [0; MAX_FRAME];
    let messages = [
        MavMessage::Heartbeat(Heartbeat {
            custom_mode: 0x10004,
            mav_type: 2,
            autopilot: 3,
            base_mode: 0x81,
            system_status: 4,
            mavlink_version: 3,
        }),
        only_message(SYS_STATUS),
        only_message(ATTITUDE),
        only_message(GLOBAL_POSITION_INT),
        only_message(RC_CHANNELS),
        only_message(COMMAND_LONG),
        only_message(COMMAND_ACK),
        only_message(COMMAND_ACK_EXTENDED),
        only_message(PARAM_VALUE),
        only_message(PARAM_SET),
        only_message(PARAM_REQUEST_READ),
        only_message(PARAM_REQUEST_LIST),
    ];
    for (message, expected) in messages.iter().zip(VECTORS) {
        let length = match message {
            MavMessage::Heartbeat(m) => me.frame(m, &mut out),
            MavMessage::SysStatus(m) => me.frame(m, &mut out),
            MavMessage::Attitude(m) => me.frame(m, &mut out),
            MavMessage::GlobalPositionInt(m) => me.frame(m, &mut out),
            MavMessage::RcChannels(m) => me.frame(m, &mut out),
            MavMessage::CommandLong(m) => me.frame(m, &mut out),
            MavMessage::CommandAck(m) => me.frame(m, &mut out),
            MavMessage::ParamValue(m) => me.frame(m, &mut out),
            MavMessage::ParamSet(m) => me.frame(m, &mut out),
            MavMessage::ParamRequestRead(m) => me.frame(m, &mut out),
            MavMessage::ParamRequestList(m) => me.frame(m, &mut out),
        };
        assert_eq!(&out[..length], *expected, "{message:?}");
    }
}

#[test]
fn signed_as_pymavlink_signs() {
    let mut me = Sender::new(255, 190);
    for _ in 0..42 {
        me.frame(&Heartbeat::default(), &mut [0; MAX_FRAME]);
    }
    me.sign(key(), 7, 0x0102_0304_0506 - 1);
    let mut out = [0; MAX_FRAME];
    let length = me.frame(
        &Heartbeat {
            mav_type: 6,
            autopilot: 8,
            system_status: 4,
            mavlink_version: 3,
            ..Default::default()
        },
        &mut out,
    );
    assert_eq!(&out[..length], SIGNED_HEARTBEAT);
}

#[test]
fn a_signature_is_checked_with_the_key_and_a_replay_refused() {
    let mut parser = Parser::new();
    // With no key, it's a frame like any other, and nobody's said its signature's right.
    let mut checked = None;
    parser.feed(SIGNED_HEARTBEAT, |frame| {
        let frame = frame.unwrap();
        checked = Some((frame.signature_checked, frame.signature));
    });
    assert_eq!(
        checked,
        Some((
            false,
            Some(Signature {
                link_id: 7,
                timestamp: 0x0102_0304_0506,
                value: [0x1e, 0x06, 0x40, 0xca, 0x9b, 0xac],
            })
        ))
    );

    parser.set_signing(Some(Signing {
        key: key(),
        require: true,
    }));
    let mut checked = false;
    parser.feed(SIGNED_HEARTBEAT, |frame| checked = frame.unwrap().signature_checked);
    assert!(checked);
    // The same again is a replay, even though it's a frame.
    assert_eq!(parse_all(&mut parser, SIGNED_HEARTBEAT), [Err(FrameError::Replay)]);

    let mut wrong = key();
    wrong[31] ^= 1;
    let mut other = Parser::new();
    other.set_signing(Some(Signing {
        key: wrong,
        require: false,
    }));
    assert_eq!(parse_all(&mut other, SIGNED_HEARTBEAT), [Err(FrameError::BadSignature)]);
    // Unsigned frames are taken unless it's said they mustn't be.
    assert!(parse_all(&mut other, HEARTBEAT)[0].is_ok());
    assert_eq!(parse_all(&mut parser, HEARTBEAT), [Err(FrameError::Unsigned)]);
    assert_eq!(parser.stats().signature_errors, 2);
}

#[test]
fn a_signature_covers_the_header_and_a_later_timestamp_is_taken() {
    let mut me = Sender::new(3, 4);
    me.sign(key(), 1, 100);
    let mut parser = Parser::new();
    parser.set_signing(Some(Signing {
        key: key(),
        require: true,
    }));
    let mut out = [0; MAX_FRAME];
    for _ in 0..3 {
        let length = me.frame(&Heartbeat::default(), &mut out);
        assert!(parse_all(&mut parser, &out[..length])[0].is_ok());
    }
    // The sequence number's under the signature, and the CRC is put right so that only the signature can tell.
    let length = me.frame(&Heartbeat::default(), &mut out);
    out[4] ^= 0x10;
    let crc = frame_crc(&out[1..HEADER_V2 + 1], Heartbeat::CRC_EXTRA);
    out[HEADER_V2 + 1..HEADER_V2 + 3].copy_from_slice(&crc.to_le_bytes());
    assert_eq!(parse_all(&mut parser, &out[..length]), [Err(FrameError::BadSignature)]);
    // Another link has timestamps of its own.
    let mut other = Sender::new(3, 4);
    other.sign(key(), 2, 50);
    let length = other.frame(&Heartbeat::default(), &mut out);
    assert!(parse_all(&mut parser, &out[..length])[0].is_ok());
    // Going back on the first is a replay, though it's never been seen.
    let mut late = Sender::new(3, 4);
    late.sign(key(), 1, 101);
    let length = late.frame(&Heartbeat::default(), &mut out);
    assert_eq!(parse_all(&mut parser, &out[..length]), [Err(FrameError::Replay)]);
}

#[test]
fn version_1_is_read_too() {
    let mut parser = Parser::new();
    let mut seen = None;
    parser.feed(HEARTBEAT_V1, |frame| {
        let frame = frame.unwrap();
        seen = Some((
            frame.version,
            frame.sequence,
            frame.system_id,
            frame.component_id,
            frame.message(),
        ));
    });
    let (version, sequence, system, component, message) = seen.unwrap();
    assert_eq!((version, sequence, system, component), (Version::V1, 200, 255, 190));
    assert_eq!(
        message,
        Some(MavMessage::Heartbeat(Heartbeat {
            mav_type: 6,
            autopilot: 8,
            system_status: 4,
            mavlink_version: 3,
            ..Default::default()
        }))
    );
    let mut broken = HEARTBEAT_V1.to_vec();
    broken[10] ^= 1;
    assert_eq!(
        parse_all(&mut Parser::new(), &broken),
        [Err(FrameError::Crc { message_id: 0 })]
    );
}

#[test]
fn a_bad_crc_is_refused_and_what_follows_still_found() {
    let mut damaged = ATTITUDE.to_vec();
    damaged[12] ^= 0x40;
    let stream = [&damaged[..], HEARTBEAT].concat();
    let mut parser = Parser::new();
    let events = parse_all(&mut parser, &stream);
    assert_eq!(events[0], Err(FrameError::Crc { message_id: 30 }));
    assert_eq!(events.last().unwrap().as_ref().unwrap().0, HEARTBEAT);
    assert_eq!(parser.stats().frames, 1);
    assert_eq!(parser.stats().crc_errors, 1);
}

#[test]
fn a_crc_without_crc_extra_is_wrong() {
    // The same bytes with a CRC of everything but CRC_EXTRA: what a sender with no definitions would make.
    let mut frame = HEARTBEAT.to_vec();
    let crc = super::crc(&frame[1..HEADER_V2 + 9]);
    frame[HEADER_V2 + 9..].copy_from_slice(&crc.to_le_bytes());
    assert_eq!(
        parse_all(&mut Parser::new(), &frame),
        [Err(FrameError::Crc { message_id: 0 })]
    );
}

#[test]
fn a_false_start_that_swallows_real_frames_gives_them_back() {
    // 0xfd and a length of 200 in front, so that the frames after it are inside what it says it is.
    let stream = [
        &[0x55, 0xfd, 200, 0, 0, 1, 1, 0, 0, 0][..],
        HEARTBEAT,
        ATTITUDE,
        PARAM_SET,
    ]
    .concat();
    let mut padded = stream.clone();
    padded.extend_from_slice(&[0; 220]);
    let mut parser = Parser::new();
    let frames: Vec<_> = parse_all(&mut parser, &padded)
        .into_iter()
        .filter_map(|e| e.ok())
        .map(|f| f.0)
        .collect();
    assert_eq!(frames, [HEARTBEAT, ATTITUDE, PARAM_SET]);
    // And without anything after them, they're found as soon as it's known the false one isn't one.
    let mut parser = Parser::new();
    let frames: Vec<_> = parse_all(&mut parser, &[&stream[..], &[0; 2]].concat())
        .into_iter()
        .filter_map(|e| e.ok())
        .map(|f| f.0)
        .collect();
    assert!(frames.is_empty(), "the false start isn't finished yet");
}

#[test]
fn an_unknown_message_is_refused_unless_asked_for() {
    let mut me = Sender::new(9, 9);
    let mut out = [0; MAX_FRAME];
    let length = me.frame_raw(12_345, 77, &[1, 2, 3], &mut out);
    let frame = out[..length].to_vec();
    assert_eq!(
        parse_all(&mut Parser::new(), &frame),
        [Err(FrameError::UnknownMessage { message_id: 12_345 })]
    );
    let mut parser = Parser::new();
    parser.accept_unknown(true);
    let mut seen = None;
    parser.feed(&frame, |frame| {
        let frame = frame.unwrap();
        seen = Some((
            frame.message_id,
            frame.payload.to_vec(),
            frame.crc_checked,
            frame.message(),
        ));
    });
    assert_eq!(seen, Some((12_345, std::vec![1, 2, 3], false, None)));
}

#[test]
fn an_incompatibility_flag_it_doesnt_know_drops_the_frame_whole() {
    let mut frame = HEARTBEAT.to_vec();
    frame[2] = 0x02;
    let crc = frame_crc(&frame[1..HEADER_V2 + 9], Heartbeat::CRC_EXTRA);
    frame[HEADER_V2 + 9..].copy_from_slice(&crc.to_le_bytes());
    let events = parse_all(&mut Parser::new(), &[&frame[..], ATTITUDE].concat());
    assert_eq!(events.len(), 2);
    assert_eq!(events[0], Err(FrameError::Incompatible { flags: 2 }));
    assert_eq!(events[1].as_ref().unwrap().0, ATTITUDE);
}

#[test]
fn trailing_zeros_go_but_never_the_first_byte() {
    let mut me = Sender::new(1, 1);
    let mut out = [0; MAX_FRAME];
    let length = me.frame(&ParamRequestList::default(), &mut out);
    assert_eq!(out[1], 1);
    assert_eq!(length, HEADER_V2 + 1 + 2);
    assert_eq!(
        only_message(&out[..length]),
        MavMessage::ParamRequestList(ParamRequestList::default())
    );
}

#[test]
fn sequence_gaps_are_counted_as_lost_across_the_wrap() {
    let mut sequences = Sequences::<2>::new();
    let mut me = Sender::new(1, 1);
    let mut other = Sender::new(2, 1);
    let mut stranger = Sender::new(3, 1);
    let mut out = [0; MAX_FRAME];
    let mut lost = 0;
    for index in 0..600u32 {
        let length = me.frame(&Heartbeat::default(), &mut out);
        // Every 100th is lost on the way, and so is a run of five that crosses 255 to 0.
        if index % 100 == 50 || (253..258).contains(&index) {
            continue;
        }
        let mut parser = Parser::new();
        parser.feed(&out[..length], |frame| lost += sequences.record(&frame.unwrap()));
        let length = other.frame(&Heartbeat::default(), &mut out);
        parser.feed(&out[..length], |frame| assert_eq!(sequences.record(&frame.unwrap()), 0));
        let length = stranger.frame(&Heartbeat::default(), &mut out);
        parser.feed(&out[..length], |frame| assert_eq!(sequences.record(&frame.unwrap()), 0));
    }
    let link = sequences.link(1, 1).unwrap();
    assert_eq!((link.lost, lost, link.received), (11, 11, 589));
    assert_eq!(sequences.link(2, 1).unwrap().lost, 0);
    assert_eq!(sequences.link(3, 1), None, "there's no room for a third");
}

#[test]
fn every_message_comes_back_as_it_went() {
    let mut rng = Rng::new(7);
    let mut me = Sender::new(1, 1);
    let mut parser = Parser::new();
    let mut out = [0; MAX_FRAME];
    for _ in 0..200 {
        let mut payload = [0u8; MAX_PAYLOAD];
        for byte in payload.iter_mut() {
            *byte = rng.next() as u8;
        }
        // Random bytes are a random message of each kind, floats and all: compared as bytes, not as values.
        macro_rules! round_trip {
            ($($kind:ident),*) => {$({
                let message = $kind::from_payload(&payload);
                let length = me.frame(&message, &mut out);
                let mut back = None;
                parser.feed(&out[..length], |frame| back = frame.unwrap().message());
                let Some(MavMessage::$kind(back)) = back else { panic!() };
                let (mut sent, mut got) = ([0; MAX_PAYLOAD], [0; MAX_PAYLOAD]);
                message.encode(&mut sent[..$kind::LEN]);
                back.encode(&mut got[..$kind::LEN]);
                assert_eq!(sent, got);
                assert_eq!(&sent[..$kind::LEN], &payload[..$kind::LEN]);
            })*};
        }
        round_trip!(
            Heartbeat,
            SysStatus,
            ParamRequestRead,
            ParamRequestList,
            ParamValue,
            ParamSet,
            Attitude,
            GlobalPositionInt,
            RcChannels,
            CommandLong,
            CommandAck
        );
    }
}

#[test]
fn frames_among_garbage_are_all_found_and_nothing_panics() {
    let mut rng = Rng::new(11);
    let mut me = Sender::new(1, 1);
    let mut out = [0; MAX_FRAME];
    let mut stream = Vec::new();
    let mut sent = Vec::new();
    for _ in 0..300 {
        // Garbage with no start bytes in it, so that every frame has to be found and none made up.
        for _ in 0..rng.pick(20) {
            let byte = rng.next() as u8;
            stream.push(if byte == STX_V1 || byte == STX_V2 { 0 } else { byte });
        }
        let length = me.frame(
            &Attitude {
                time_boot_ms: rng.next() as u32,
                ..Default::default()
            },
            &mut out,
        );
        stream.extend_from_slice(&out[..length]);
        sent.push(out[..length].to_vec());
    }
    let mut parser = Parser::new();
    let found: Vec<_> = parse_all(&mut parser, &stream)
        .into_iter()
        .filter_map(|e| e.ok())
        .map(|f| f.0)
        .collect();
    assert_eq!(found, sent);
    // And noise that does have them in it.
    let mut parser = Parser::new();
    parser.accept_unknown(true);
    parser.set_signing(Some(Signing {
        key: key(),
        require: false,
    }));
    for _ in 0..200_000 {
        let byte = if rng.pick(8) == 0 { STX_V2 } else { rng.next() as u8 };
        parser.feed(&[byte], |_| {});
    }
}
