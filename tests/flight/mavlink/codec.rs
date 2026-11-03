//! `kcore::mavlink` on each CPU, as its host tests can't say what a big-endian or 32-bit one makes of it:
//! frames pymavlink 2.4.50 made, read and made again byte for byte, a signature checked, and a stream
//! with damage in it. Nothing's on the other end here: `gcs` is for that.
#![no_std]
#![no_main]

use hermes_kcore::mavlink::{
    Attitude, FrameError, Heartbeat, MAX_FRAME, MavMessage, Parser, Sender, Signing, crc, sha256::sha256,
};

// From pymavlink 2.4.50: a HEARTBEAT from 1/1 at sequence 0, type 2, autopilot 3, base mode 0x81, custom mode
// 0x10004, status 4, version 3; an ATTITUDE at 2, of 123456 ms, 0.5, -0.25, 3.0, 0.01, -0.02, 0.0; and a
// ground station's HEARTBEAT from 255/190 at 42, signed with the key 0 to 31, link 7, timestamp 0x010203040506.
const HEARTBEAT: &[u8] = &[
    0xfd, 0x09, 0x00, 0x00, 0x00, 0x01, 0x01, 0x00, 0x00, 0x00, 0x04, 0x00, 0x01, 0x00, 0x02, 0x03, 0x81, 0x04, 0x03,
    0xbc, 0xd7,
];
const ATTITUDE: &[u8] = &[
    0xfd, 0x18, 0x00, 0x00, 0x02, 0x01, 0x01, 0x1e, 0x00, 0x00, 0x40, 0xe2, 0x01, 0x00, 0x00, 0x00, 0x00, 0x3f, 0x00,
    0x00, 0x80, 0xbe, 0x00, 0x00, 0x40, 0x40, 0x0a, 0xd7, 0x23, 0x3c, 0x0a, 0xd7, 0xa3, 0xbc, 0xca, 0xf5,
];
const SIGNED_HEARTBEAT: &[u8] = &[
    0xfd, 0x09, 0x01, 0x00, 0x2a, 0xff, 0xbe, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x06, 0x08, 0x00, 0x04, 0x03,
    0x2e, 0xbf, 0x07, 0x06, 0x05, 0x04, 0x03, 0x02, 0x01, 0x1e, 0x06, 0x40, 0xca, 0x9b, 0xac,
];

fn key() -> [u8; 32] {
    core::array::from_fn(|i| i as u8)
}

fn heartbeat() -> Heartbeat {
    Heartbeat {
        custom_mode: 0x10004,
        mav_type: 2,
        autopilot: 3,
        base_mode: 0x81,
        system_status: 4,
        mavlink_version: 3,
    }
}

fn attitude() -> Attitude {
    Attitude {
        time_boot_ms: 123456,
        roll: 0.5,
        pitch: -0.25,
        yaw: 3.0,
        rollspeed: 0.01,
        pitchspeed: -0.02,
        yawspeed: 0.0,
    }
}

hermes::ktest! {
    fn the_checks_are_as_on_the_host() {
        assert_eq!(crc(b"123456789"), 0x6f91);
        let hash = sha256(&[b"abc"]);
        assert_eq!(hash[..4], [0xba, 0x78, 0x16, 0xbf]);
        assert_eq!(hash[28..], [0xf2, 0x00, 0x15, 0xad]);
    }

    fn what_pymavlink_made_is_read_and_made_again() {
        let mut parser = Parser::new();
        let mut seen = [None; 2];
        let mut count = 0;
        parser.feed(&[HEARTBEAT, ATTITUDE].concat_into::<57>(), |frame| {
            seen[count] = frame.unwrap().message();
            count += 1;
        });
        assert_eq!(seen, [Some(MavMessage::Heartbeat(heartbeat())), Some(MavMessage::Attitude(attitude()))]);
        let mut me = Sender::new(1, 1);
        let mut out = [0; MAX_FRAME];
        let length = me.frame(&heartbeat(), &mut out);
        assert_eq!(&out[..length], HEARTBEAT);
        me.frame(&heartbeat(), &mut out);
        let length = me.frame(&attitude(), &mut out);
        assert_eq!(&out[..length], ATTITUDE);
    }

    fn a_signature_is_checked_and_made() {
        let mut parser = Parser::new();
        parser.set_signing(Some(Signing { key: key(), require: true }));
        let mut checked = false;
        parser.feed(SIGNED_HEARTBEAT, |frame| checked = frame.unwrap().signature_checked);
        assert!(checked);
        let mut again = None;
        parser.feed(SIGNED_HEARTBEAT, |frame| again = frame.err());
        assert_eq!(again, Some(FrameError::Replay));
        // With one bit of the key different, the hash this CPU makes isn't the one pymavlink's made.
        let mut wrong = key();
        wrong[0] ^= 0x80;
        let mut other = Parser::new();
        other.set_signing(Some(Signing { key: wrong, require: true }));
        let mut refused = None;
        other.feed(SIGNED_HEARTBEAT, |frame| refused = frame.err());
        assert_eq!(refused, Some(FrameError::BadSignature));
        let mut me = Sender::new(255, 190);
        for _ in 0..42 {
            me.frame(&Heartbeat::default(), &mut [0; MAX_FRAME]);
        }
        me.sign(key(), 7, 0x0102_0304_0506 - 1);
        let mut out = [0; MAX_FRAME];
        let length = me.frame(
            &Heartbeat { mav_type: 6, autopilot: 8, system_status: 4, mavlink_version: 3, ..Default::default() },
            &mut out,
        );
        assert_eq!(&out[..length], SIGNED_HEARTBEAT);
    }

    fn damage_is_refused_and_what_follows_found() {
        let mut stream = [0u8; 2 + 36 + 21];
        stream[..2].copy_from_slice(&[0x55, 0xaa]);
        stream[2..38].copy_from_slice(ATTITUDE);
        stream[20] ^= 0x01;
        stream[38..].copy_from_slice(HEARTBEAT);
        let mut parser = Parser::new();
        let (mut frames, mut crc_errors) = (0, 0);
        parser.feed(&stream, |frame| match frame {
            Ok(frame) => {
                assert_eq!(frame.message(), Some(MavMessage::Heartbeat(heartbeat())));
                frames += 1;
            }
            Err(FrameError::Crc { message_id: 30 }) => crc_errors += 1,
            Err(error) => panic!("{error:?}"),
        });
        assert_eq!((frames, crc_errors), (1, 1));
    }
}

/// Slices end to end in an array, as there's no allocator to concatenate them with.
trait ConcatInto {
    fn concat_into<const N: usize>(&self) -> [u8; N];
}

impl ConcatInto for [&[u8]] {
    fn concat_into<const N: usize>(&self) -> [u8; N] {
        let mut out = [0; N];
        let mut at = 0;
        for piece in self {
            out[at..at + piece.len()].copy_from_slice(piece);
            at += piece.len();
        }
        assert_eq!(at, N);
        out
    }
}

hermes::ktest_main!("mavlink_codec");
