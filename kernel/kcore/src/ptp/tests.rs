//! PTP against frames linuxptp's ptp4l 4.2 sent, captured on a veth pair, and two or three clocks on a
//! simulated wire, whose local clocks run at different rates from different times.

use super::bmca::{self, Comparison, Dataset, Recommended};
use super::clock::SoftClock;
use super::message::{self, Body, ClockQuality, PortIdentity, Timestamp};
use super::port::{Config, DelayMechanism, Event, Port, State};
use super::servo::{PiServo, ServoConfig, ServoState};
use super::transport::{self, Transport};
use crate::testutil::Rng;
use core::net::Ipv4Addr;
use std::vec;
use std::vec::Vec;

fn hex(text: &str) -> Vec<u8> {
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap())
        .collect()
}

// What ptp4l sent: as master on its own, by UDP over IPv4 and on Ethernet, with E2E, and in gPTP mode against
// another ptp4l, which answered its Pdelay_Req. veth leaves UDP's checksum for hardware to finish, so the three
// UDP frames' checksums are as Linux would have finished them, and the rest is as captured.
const UDP_ANNOUNCE: &str = concat!(
    "01005e0001814e20e005255d08004500005cf15840000111e4b5c0000201e000",
    "0181014001400048fe080b120040000000000000000000000000000000004e20",
    "e0fffe05255d0001000000010000000000000000000000250064f8feffff804e",
    "20e0fffe05255d0000a0",
);
const UDP_SYNC: &str = concat!(
    "01005e0001814e20e005255d080045000048f1e640000111e43bc0000201e000",
    "0181013f013f003403c50012002c000002000000000000000000000000004e20",
    "e0fffe05255d0001000000fe00000000000000000000",
);
const UDP_FOLLOW_UP: &str = concat!(
    "01005e0001814e20e005255d080045000048f1e740000111e43ac0000201e000",
    "018101400140003426990812002c000000000000000000000000000000004e20",
    "e0fffe05255d0001000000fe00006aeb7c360689e97e",
);
const L2_ANNOUNCE: &str = concat!(
    "011b190000006a30468018a488f70b1200400000000000000000000000000000",
    "00006a3046fffe8018a40001000000010000000000000000000000250064f8fe",
    "ffff806a3046fffe8018a40000a0",
);
const L2_SYNC: &str = concat!(
    "011b190000006a30468018a488f70012002c0000020000000000000000000000",
    "00006a3046fffe8018a40001000000fe00000000000000000000",
);
const L2_FOLLOW_UP: &str = concat!(
    "011b190000006a30468018a488f70812002c0000000000000000000000000000",
    "00006a3046fffe8018a40001000000fe00006aeb7c422d1a6773",
);
const GPTP_PDELAY_REQ: &str = concat!(
    "0180c200000e229d2138f4cf88f7121200360000000000000000000000000000",
    "0000229d21fffe38f4cf00010000000000000000000000000000000000000000",
    "00000000",
);
const GPTP_PDELAY_RESP: &str = concat!(
    "0180c200000e2a9ccc9ebaba88f7131200360000020000000000000000000000",
    "00002a9cccfffe9ebaba00010000007f00006aeb7c5016fe539f229d21fffe38",
    "f4cf0001",
);
const GPTP_PDELAY_RESP_FOLLOW_UP: &str = concat!(
    "0180c200000e2a9ccc9ebaba88f71a1200360000000000000000000000000000",
    "00002a9cccfffe9ebaba00010000007f00006aeb7c5016ff41a2229d21fffe38",
    "f4cf0001",
);
const GPTP_ANNOUNCE: &str = concat!(
    "0180c200000e229d2138f4cf88f71b12004c0000000000000000000000000000",
    "0000229d21fffe38f4cf0001000000000000000000000000000000250064f8fe",
    "ffff80229d21fffe38f4cf0000a000080008229d21fffe38f4cf",
);
const GPTP_SYNC: &str = concat!(
    "0180c200000e229d2138f4cf88f71012002c0000020000000000000000000000",
    "0000229d21fffe38f4cf0001000000fe00000000000000000000",
);
const GPTP_FOLLOW_UP: &str = concat!(
    "0180c200000e229d2138f4cf88f71812004c0000000000000000000000000000",
    "0000229d21fffe38f4cf0001000000fe00006aeb7c522a6ffc170003001c0080",
    "c200000100000000000000000000000000000000000000000000",
);

const PTP4L_L2: [u8; 8] = [0x6a, 0x30, 0x46, 0xff, 0xfe, 0x80, 0x18, 0xa4];
const PTP4L_GPTP: [u8; 8] = [0x22, 0x9d, 0x21, 0xff, 0xfe, 0x38, 0xf4, 0xcf];

/// The message in one of those frames.
fn message_of(frame: &str) -> Vec<u8> {
    let frame = hex(frame);
    let at = if frame[12..14] == [0x08, 0x00] { 42 } else { 14 };
    frame[at..].to_vec()
}

#[test]
fn ptp4l_announce_is_read_as_it_was_meant() {
    let m = message::parse(&message_of(L2_ANNOUNCE)).unwrap();
    assert_eq!(m.header.kind, message::ANNOUNCE);
    assert_eq!(m.header.sdo, 0);
    assert_eq!(m.header.version, 0x12);
    assert_eq!(m.header.log_interval, 1);
    assert_eq!(
        m.header.source,
        PortIdentity {
            clock: PTP4L_L2,
            port: 1
        }
    );
    let Body::Announce(a) = m.body else { panic!() };
    assert_eq!((a.utc_offset, a.priority1, a.priority2), (37, 100, 128));
    assert_eq!(
        a.quality,
        ClockQuality {
            class: 248,
            accuracy: 0xfe,
            variance: 0xffff
        }
    );
    assert_eq!((a.grandmaster, a.steps_removed, a.time_source), (PTP4L_L2, 0, 0xa0));
    assert_eq!(a.path_len, 0);
}

#[test]
fn ptp4l_sync_and_follow_up_are_read() {
    let sync = message::parse(&message_of(L2_SYNC)).unwrap();
    assert_eq!(sync.header.flags, message::FLAG_TWO_STEP);
    assert_eq!(sync.header.log_interval, -2);
    let follow_up = message::parse(&message_of(L2_FOLLOW_UP)).unwrap();
    assert_eq!(follow_up.header.sequence, sync.header.sequence);
    let Body::FollowUp { precise_origin, info } = follow_up.body else {
        panic!()
    };
    // The host's clock, as ptp4l reads it with software timestamps: early November 2026.
    assert_eq!(precise_origin.seconds, 0x6aeb_7c42);
    assert_eq!(precise_origin.nanos, 0x2d1a_6773);
    assert_eq!(info, None);
}

#[test]
fn ptp4l_gptp_messages_are_read() {
    let announce = message::parse(&message_of(GPTP_ANNOUNCE)).unwrap();
    assert_eq!(announce.header.sdo, 1);
    let Body::Announce(a) = announce.body else { panic!() };
    assert_eq!(a.path_len, 1);
    assert_eq!(a.path[0], PTP4L_GPTP);
    let follow_up = message::parse(&message_of(GPTP_FOLLOW_UP)).unwrap();
    let Body::FollowUp { info, .. } = follow_up.body else {
        panic!()
    };
    assert_eq!(info, Some(message::FollowUpInfo::default()));
    let response = message::parse(&message_of(GPTP_PDELAY_RESP)).unwrap();
    let Body::PdelayResp {
        request_receipt,
        requesting,
    } = response.body
    else {
        panic!()
    };
    assert_eq!(
        requesting,
        PortIdentity {
            clock: PTP4L_GPTP,
            port: 1
        }
    );
    assert_eq!(response.header.flags, message::FLAG_TWO_STEP);
    let follow_up = message::parse(&message_of(GPTP_PDELAY_RESP_FOLLOW_UP)).unwrap();
    let Body::PdelayRespFollowUp { response_origin, .. } = follow_up.body else {
        panic!()
    };
    // The responder's turnaround: from taking the request in to sending its answer.
    let turnaround = response_origin.to_nanos() - request_receipt.to_nanos();
    assert!((0..10_000_000).contains(&turnaround), "{turnaround}");
}

#[test]
fn what_ptp4l_sent_is_written_back_byte_for_byte() {
    for frame in [
        UDP_ANNOUNCE,
        UDP_SYNC,
        UDP_FOLLOW_UP,
        L2_ANNOUNCE,
        L2_SYNC,
        L2_FOLLOW_UP,
        GPTP_PDELAY_REQ,
        GPTP_PDELAY_RESP,
        GPTP_PDELAY_RESP_FOLLOW_UP,
        GPTP_ANNOUNCE,
        GPTP_SYNC,
        GPTP_FOLLOW_UP,
    ] {
        let original = message_of(frame);
        let m = message::parse(&original).unwrap();
        let mut out = [0; message::MAX_MESSAGE];
        let length = message::write(&m.header, &m.body, &mut out);
        assert_eq!(&out[..length], &original[..], "{frame}");
    }
}

#[test]
fn ptp4l_udp_frames_are_taken_out_of_their_datagrams() {
    let ours = Transport::UdpIpv4 {
        address: Ipv4Addr::new(192, 0, 2, 2),
    };
    for frame in [UDP_ANNOUNCE, UDP_SYNC, UDP_FOLLOW_UP] {
        let bytes = hex(frame);
        assert_eq!(transport::unframe(ours, [2, 0, 0, 0, 0, 1], &bytes), Some(&bytes[42..]));
        // Not with its UDP checksum wrong.
        let mut broken = bytes.clone();
        let last = broken.len() - 1;
        broken[last] ^= 1;
        assert_eq!(transport::unframe(ours, [2, 0, 0, 0, 0, 1], &broken), None);
        // Nor what this sent itself.
        assert_eq!(transport::unframe(ours, bytes[6..12].try_into().unwrap(), &bytes), None);
    }
    // Ethernet's aren't UDP's.
    assert_eq!(transport::unframe(ours, [2, 0, 0, 0, 0, 1], &hex(L2_SYNC)), None);
    let l2 = Transport::Ethernet { gptp: false };
    let bytes = hex(L2_SYNC);
    assert_eq!(transport::unframe(l2, [2, 0, 0, 0, 0, 1], &bytes), Some(&bytes[14..]));
    let bytes = hex(GPTP_SYNC);
    assert_eq!(transport::unframe(l2, [2, 0, 0, 0, 0, 1], &bytes), Some(&bytes[14..]));
}

#[test]
fn frames_made_here_are_what_ptp4l_makes() {
    // ptp4l's Sync, as this would frame it from the same address: only the IP ID and the padding differ.
    let original = hex(UDP_SYNC);
    let message = message::parse(&original[42..]).unwrap();
    let address = Ipv4Addr::new(192, 0, 2, 1);
    let transport = Transport::UdpIpv4 { address };
    let mut out = [0; transport::MAX_FRAME];
    let at = transport::offset(transport);
    let length = message::write(&message.header, &message.body, &mut out[at..]);
    let tx = super::port::Tx {
        length,
        kind: message::SYNC,
        event: true,
        peer: false,
    };
    let ip_id = u16::from_be_bytes([original[18], original[19]]);
    let framed = transport::frame(transport, original[6..12].try_into().unwrap(), &tx, ip_id, &mut out);
    assert_eq!(&out[..framed], &original[..]);
    // A general message goes to 320, and the peer delay mechanism's to 224.0.0.107.
    let tx = super::port::Tx {
        event: false,
        peer: true,
        ..tx
    };
    transport::frame(transport, [2, 0, 0, 0, 0, 1], &tx, 1, &mut out);
    assert_eq!(&out[0..6], &[0x01, 0x00, 0x5e, 0x00, 0x00, 0x6b]);
    assert_eq!(&out[30..34], &[224, 0, 0, 107]);
    assert_eq!(u16::from_be_bytes([out[36], out[37]]), transport::GENERAL_PORT);
    // On Ethernet, and short, it's padded out to the least a frame can be.
    let l2 = Transport::Ethernet { gptp: true };
    let tx = super::port::Tx { peer: false, ..tx };
    assert_eq!(transport::frame(l2, [2, 0, 0, 0, 0, 1], &tx, 0, &mut out), 60);
    assert_eq!(&out[0..6], &transport::PDELAY_MAC);
    let l2 = Transport::Ethernet { gptp: false };
    transport::frame(l2, [2, 0, 0, 0, 0, 1], &tx, 0, &mut out);
    assert_eq!(&out[0..6], &transport::PRIMARY_MAC);
    assert_eq!(&out[12..14], &[0x88, 0xf7]);
}

#[test]
fn malformed_messages_are_refused() {
    let good = message_of(L2_FOLLOW_UP);
    assert!(message::parse(&good).is_some());
    // Version 1.
    let mut bad = good.clone();
    bad[1] = 0x01;
    assert!(message::parse(&bad).is_none());
    // Longer than what came.
    let mut bad = good.clone();
    bad[3] += 1;
    assert!(message::parse(&bad).is_none());
    // Too short for a Follow_Up.
    let mut bad = good.clone();
    bad[3] = 40;
    assert!(message::parse(&bad).is_none());
    // A second's worth of nanoseconds.
    let mut bad = good.clone();
    bad[40..44].copy_from_slice(&1_000_000_000u32.to_be_bytes());
    assert!(message::parse(&bad).is_none());
    let mut rng = Rng::new(7);
    for _ in 0..20_000 {
        let length = rng.pick(80);
        let mut data: Vec<u8> = (0..length).map(|_| rng.next() as u8).collect();
        if length > 4 && rng.pick(2) == 0 {
            data[1] = 0x12;
            data[2..4].copy_from_slice(&(length as u16).to_be_bytes());
        }
        let _ = message::parse(&data);
    }
}

#[test]
fn timestamps_and_corrections() {
    let t = Timestamp::from_nanos(1_793_817_592_148_659_315);
    assert_eq!((t.seconds, t.nanos), (1_793_817_592, 148_659_315));
    assert_eq!(t.to_nanos(), 1_793_817_592_148_659_315);
    assert_eq!(Timestamp::from_nanos(-5), Timestamp::default());
    let mut m = message::parse(&message_of(L2_SYNC)).unwrap();
    m.header.correction = 1_500 << 16 | 0x8000;
    assert_eq!(m.header.correction_nanos(), 1_500);
    m.header.correction = -(1_500 << 16);
    assert_eq!(m.header.correction_nanos(), -1_500);
}

fn dataset(priority1: u8, class: u8, grandmaster: u8, steps: u16, sender: u8, receiver: u8) -> Dataset {
    let identity = |n: u8| PortIdentity { clock: [n; 8], port: 1 };
    Dataset {
        priority1,
        quality: ClockQuality {
            class,
            accuracy: 0xfe,
            variance: 0xffff,
        },
        priority2: 128,
        grandmaster: [grandmaster; 8],
        steps_removed: steps,
        sender: identity(sender),
        receiver: identity(receiver),
    }
}

#[test]
fn the_best_master_by_figure_34() {
    // Lower is better, field by field, in order.
    let a = dataset(100, 248, 9, 0, 9, 1);
    let b = dataset(128, 6, 2, 0, 2, 1);
    assert_eq!(bmca::compare(&a, &b), Comparison::ABetter);
    assert_eq!(bmca::compare(&b, &a), Comparison::BBetter);
    let b = dataset(100, 6, 2, 0, 2, 1);
    assert_eq!(bmca::compare(&a, &b), Comparison::BBetter);
    let mut b = dataset(100, 248, 2, 0, 2, 1);
    b.quality.accuracy = 0x21;
    assert_eq!(bmca::compare(&a, &b), Comparison::BBetter);
    let mut b = dataset(100, 248, 2, 0, 2, 1);
    b.quality.variance = 0x4e5d;
    assert_eq!(bmca::compare(&a, &b), Comparison::BBetter);
    let mut b = dataset(100, 248, 2, 0, 2, 1);
    b.priority2 = 127;
    assert_eq!(bmca::compare(&a, &b), Comparison::BBetter);
    // Last of all, the identity.
    let b = dataset(100, 248, 2, 0, 2, 1);
    assert_eq!(bmca::compare(&a, &b), Comparison::BBetter);
    assert_eq!(bmca::compare(&b, &a), Comparison::ABetter);
}

#[test]
fn the_same_grandmaster_by_figure_35() {
    // Two or more steps apart: the nearer.
    assert_eq!(
        bmca::compare(&dataset(1, 1, 5, 1, 6, 1), &dataset(1, 1, 5, 3, 7, 1)),
        Comparison::ABetter
    );
    assert_eq!(
        bmca::compare(&dataset(1, 1, 5, 3, 6, 1), &dataset(1, 1, 5, 1, 7, 1)),
        Comparison::BBetter
    );
    // Two or more apart is the nearer outright, not by topology, whichever way the further one came.
    assert_eq!(
        bmca::compare(&dataset(1, 1, 5, 3, 1, 6), &dataset(1, 1, 5, 1, 7, 1)),
        Comparison::BBetter
    );
    assert_eq!(
        bmca::compare(&dataset(1, 1, 5, 1, 7, 1), &dataset(1, 1, 5, 3, 1, 6)),
        Comparison::ABetter
    );
    // One step apart: by topology, if the further came through the receiver.
    assert_eq!(
        bmca::compare(&dataset(1, 1, 5, 2, 6, 1), &dataset(1, 1, 5, 1, 7, 1)),
        Comparison::BBetter
    );
    assert_eq!(
        bmca::compare(&dataset(1, 1, 5, 2, 1, 6), &dataset(1, 1, 5, 1, 7, 1)),
        Comparison::BBetterByTopology
    );
    assert_eq!(
        bmca::compare(&dataset(1, 1, 5, 1, 7, 1), &dataset(1, 1, 5, 2, 1, 6)),
        Comparison::ABetterByTopology
    );
    assert_eq!(
        bmca::compare(&dataset(1, 1, 5, 2, 6, 6), &dataset(1, 1, 5, 1, 7, 1)),
        Comparison::Error1
    );
    // As far: the lower sender, then the lower receiving port.
    assert_eq!(
        bmca::compare(&dataset(1, 1, 5, 1, 6, 1), &dataset(1, 1, 5, 1, 7, 1)),
        Comparison::ABetterByTopology
    );
    assert_eq!(
        bmca::compare(&dataset(1, 1, 5, 1, 7, 1), &dataset(1, 1, 5, 1, 6, 1)),
        Comparison::BBetterByTopology
    );
    let mut a = dataset(1, 1, 5, 1, 6, 1);
    let b = a;
    a.receiver.port = 2;
    assert_eq!(bmca::compare(&a, &b), Comparison::BBetterByTopology);
    assert_eq!(bmca::compare(&b, &b), Comparison::Error2);
}

#[test]
fn what_the_algorithm_recommends() {
    let own = dataset(128, 248, 3, 0, 3, 3);
    let better = dataset(100, 248, 9, 0, 9, 3);
    let worse = dataset(200, 248, 1, 0, 1, 3);
    assert_eq!(bmca::recommend(&own, None, false), Some(Recommended::Master));
    assert_eq!(bmca::recommend(&own, Some(&better), false), Some(Recommended::Slave));
    assert_eq!(bmca::recommend(&own, Some(&worse), false), Some(Recommended::Master));
    // A slave-only clock never masters.
    assert_eq!(bmca::recommend(&own, None, true), None);
    assert_eq!(bmca::recommend(&own, Some(&worse), true), None);
    assert_eq!(bmca::recommend(&own, Some(&better), true), Some(Recommended::Slave));
    // A clock of class 1 to 127 is passive, not a slave.
    let primary = dataset(128, 6, 3, 0, 3, 3);
    let better = dataset(100, 6, 9, 0, 9, 3);
    assert_eq!(
        bmca::recommend(&primary, Some(&better), false),
        Some(Recommended::Passive)
    );
}

#[test]
fn a_soft_clock_slews_without_jumping() {
    let mut clock = SoftClock::new();
    clock.set(1_000, 5_000_000_000);
    assert_eq!(clock.at(1_000), 5_000_000_000);
    assert_eq!(clock.at(1_001_000), 5_001_000_000);
    clock.set_rate_ppb(1_001_000, 100_000.0);
    assert_eq!(clock.at(1_001_000), 5_001_000_000);
    // 100 ppm fast: a second's 100 microseconds more.
    assert_eq!(clock.at(1_001_001_000), 6_001_100_000);
    clock.set_rate_ppb(1_001_001_000, -50.5);
    assert_eq!(clock.at(1_001_001_000), 6_001_100_000);
    assert_eq!(clock.at(2_001_001_000), 7_001_099_949);
    assert!((clock.rate_ppb() + 50.5).abs() < 1e-9);
    clock.step(2_001_001_000, -1_099_949);
    assert_eq!(clock.at(2_001_001_000), 7_000_000_000);
    let mut last = i64::MIN;
    for local in (0..10_000_000_000i64).step_by(7_777_777) {
        let now = clock.at(local);
        assert!(now >= last);
        last = now;
    }
}

#[test]
fn the_servo_estimates_then_steps_then_holds() {
    let mut servo = PiServo::new(ServoConfig::DEFAULT, 0.0);
    // linuxptp's terms at a second, and at 2^-3 of one.
    assert_eq!(servo.terms(), (0.7, 0.3));
    servo.set_interval(0.125);
    let (kp, ki) = servo.terms();
    assert!((kp - 0.7 * 0.125f64.powf(-0.3)).abs() < 1e-9, "{kp}");
    assert!((ki - 0.3 * 0.125f64.powf(0.4)).abs() < 1e-9, "{ki}");
    servo.set_interval(1.0);
    // A clock 50 ppm fast, starting 1 ms ahead.
    assert_eq!(servo.sample(1_000_000, 0), (0.0, ServoState::Unlocked));
    let (ppb, state) = servo.sample(1_050_000, 1_000_000_000);
    assert_eq!(state, ServoState::Jump);
    assert!((ppb - 50_000.0).abs() < 1e-6, "{ppb}");
    // Then small offsets are worked off, proportionally and by the integral.
    let (ppb, state) = servo.sample(100, 2_000_000_000);
    assert_eq!(state, ServoState::Locked);
    assert!((ppb - (50_000.0 + 0.7 * 100.0 + 0.3 * 100.0)).abs() < 1e-6, "{ppb}");
    // The integral's kept: the same offset again moves it further.
    let (again, _) = servo.sample(100, 2_125_000_000);
    assert!(
        (again - (50_000.0 + 0.3 * 100.0 + 0.7 * 100.0 + 0.3 * 100.0)).abs() < 1e-6,
        "{again}"
    );
    // But never past the most it may.
    let (ppb, _) = servo.sample(1_000_000_000, 3_000_000_000);
    assert_eq!(ppb, 500_000.0);
    // Within the first step's threshold, it doesn't step.
    let mut servo = PiServo::new(ServoConfig::DEFAULT, 0.0);
    servo.sample(10_000, 0);
    assert_eq!(servo.sample(10_000, 1_000_000_000).1, ServoState::Locked);
    // A step threshold sends it back to the start.
    let mut servo = PiServo::new(
        ServoConfig {
            step_threshold: 1_000,
            ..ServoConfig::DEFAULT
        },
        0.0,
    );
    servo.sample(0, 0);
    servo.sample(0, 1_000_000_000);
    assert_eq!(servo.sample(5_000, 2_000_000_000).1, ServoState::Unlocked);
    assert_eq!(servo.sample(5_000, 3_000_000_000).1, ServoState::Unlocked);
}

// Clocks on a simulated wire.

struct Node {
    port: Port,
    clock: SoftClock,
    /// Its local clock against true time: so many parts per billion fast, from so many nanoseconds.
    ppb: i64,
    base: i64,
    up: bool,
}

impl Node {
    fn new(config: Config, identity: u8, ppb: i64, base: i64, time: i64) -> Self {
        let mut clock = SoftClock::new();
        clock.set(0, time);
        let mut node = Self {
            port: Port::new(config, [identity; 8], &clock, 0),
            clock,
            ppb,
            base,
            up: true,
        };
        node.port = Port::new(config, [identity; 8], &node.clock, node.local(0));
        node
    }

    fn local(&self, t: i64) -> i64 {
        self.base + t + (i128::from(t) * i128::from(self.ppb) / 1_000_000_000) as i64
    }

    /// Its PTP time at true time `t`.
    fn time(&self, t: i64) -> i64 {
        self.clock.at(self.local(t))
    }
}

struct Wire {
    nodes: Vec<Node>,
    /// Each way, in nanoseconds, and how much more it can be, at random.
    delay: i64,
    jitter: i64,
    rng: Rng,
    in_flight: Vec<(i64, usize, Vec<u8>)>,
    t: i64,
}

const STEP: i64 = 50_000;

impl Wire {
    fn new(nodes: Vec<Node>, delay: i64, jitter: i64) -> Self {
        Self {
            nodes,
            delay,
            jitter,
            rng: Rng::new(3),
            in_flight: Vec::new(),
            t: 0,
        }
    }

    fn run_for(&mut self, seconds: f64) {
        let until = self.t + (seconds * 1e9) as i64;
        let mut buffer = [0; message::MAX_MESSAGE];
        while self.t < until {
            let t = self.t;
            self.in_flight.sort_by_key(|(at, _, _)| *at);
            while self.in_flight.first().is_some_and(|(at, _, _)| *at <= t) {
                let (at, to, data) = self.in_flight.remove(0);
                let node = &mut self.nodes[to];
                if node.up {
                    let rx = node.local(at);
                    node.port.receive(&mut node.clock, &data, rx);
                }
            }
            let count = self.nodes.len();
            for from in 0..count {
                if !self.nodes[from].up {
                    continue;
                }
                let node = &mut self.nodes[from];
                let now = node.local(t);
                node.port.poll(&mut node.clock, now);
                while let Some(tx) = node.port.transmit(&node.clock, now, &mut buffer) {
                    if tx.event {
                        node.port.transmitted(&node.clock, now);
                    }
                    for to in (0..count).filter(|&to| to != from) {
                        let extra = if self.jitter > 0 {
                            self.rng.below(self.jitter as u64) as i64
                        } else {
                            0
                        };
                        self.in_flight
                            .push((t + self.delay + extra, to, buffer[..tx.length].to_vec()));
                    }
                }
            }
            self.t += STEP;
        }
    }

    /// How far a node's time is from another's, now.
    fn apart(&self, a: usize, b: usize) -> i64 {
        self.nodes[a].time(self.t) - self.nodes[b].time(self.t)
    }
}

/// 2026, in PTP's nanoseconds.
const EPOCH: i64 = 1_793_817_592_000_000_000;

fn fast(config: Config) -> Config {
    Config {
        log_sync_interval: -3,
        log_min_delay_req_interval: -3,
        log_announce_interval: 0,
        ..config
    }
}

#[test]
fn a_slave_follows_its_master_by_e2e_and_takes_over_when_it_goes() {
    let master = fast(Config {
        priority1: 100,
        ..Config::DEFAULT
    });
    // The slave's local clock is 100 ppm fast, and its PTP clock starts at the epoch, years behind.
    let mut wire = Wire::new(
        vec![
            Node::new(master, 1, 0, 0, EPOCH),
            Node::new(fast(Config::DEFAULT), 2, 100_000, 777_000_000, 0),
        ],
        40_000,
        0,
    );
    wire.run_for(40.0);
    let slave = &wire.nodes[1];
    assert_eq!(slave.port.state(), State::Slave);
    assert_eq!(wire.nodes[0].port.state(), State::Master);
    let status = slave.port.status(&slave.clock);
    assert_eq!(status.grandmaster, [1; 8]);
    assert_eq!(status.parent.map(|p| p.clock), Some([1; 8]));
    // The delay, to within the steps the simulation takes; and the rate, which undoes the 100 ppm.
    let delay = status.path_delay.unwrap();
    assert!((delay - 40_000).abs() <= STEP, "{delay}");
    assert!((status.frequency + 99_990.0).abs() < 50.0, "{}", status.frequency);
    assert!(wire.apart(1, 0).abs() < STEP, "{}", wire.apart(1, 0));
    assert!(status.delay_responses > 100 && status.syncs > 200);
    // The master goes: three Announce intervals later, the slave is the master, and has kept time.
    wire.nodes[0].up = false;
    wire.run_for(5.0);
    let slave = &wire.nodes[1];
    assert_eq!(slave.port.state(), State::Master);
    assert!(wire.apart(1, 0).abs() < 2 * STEP, "{}", wire.apart(1, 0));
}

#[test]
fn the_slave_tells_what_happened() {
    let master = fast(Config {
        priority1: 100,
        ..Config::DEFAULT
    });
    let mut wire = Wire::new(
        vec![
            Node::new(master, 1, 0, 0, EPOCH),
            Node::new(fast(Config::DEFAULT), 2, 0, 0, 0),
        ],
        10_000,
        0,
    );
    wire.run_for(10.0);
    let mut events = Vec::new();
    while let Some(event) = wire.nodes[1].port.take_event() {
        events.push(event);
    }
    // Both their announce timers ran out together, so it was master for a moment, until it heard a better one.
    let parent = PortIdentity { clock: [1; 8], port: 1 };
    let state = |from, to| Event::State { from, to };
    assert_eq!(events[0], state(State::Listening, State::Master));
    assert_eq!(events[1], Event::Parent(parent));
    assert_eq!(events[2], state(State::Master, State::Uncalibrated));
    assert!(
        matches!(events[3], Event::Stepped(step) if (step - EPOCH).abs() < 1_000_000),
        "{events:?}"
    );
    assert_eq!(events[4], state(State::Uncalibrated, State::Slave));
    assert_eq!(events.len(), 5);
}

#[test]
fn a_master_with_jitter_on_the_wire_is_followed_to_within_it() {
    let master = fast(Config {
        priority1: 100,
        ..Config::DEFAULT
    });
    let slave = fast(Config {
        servo: ServoConfig::SOFTWARE,
        ..Config::DEFAULT
    });
    let mut wire = Wire::new(
        vec![
            Node::new(master, 1, -20_000, 0, EPOCH),
            Node::new(slave, 2, 30_000, 5, EPOCH + 3_000_000),
        ],
        100_000,
        200_000,
    );
    wire.run_for(90.0);
    // Each sample moves the frequency by the noise on it, so it's the mean over a while that's the rate.
    let mut sum = 0.0;
    let mut worst: i64 = 0;
    for _ in 0..100 {
        wire.run_for(0.1);
        let slave = &wire.nodes[1];
        assert_eq!(slave.port.state(), State::Slave);
        sum += slave.port.status(&slave.clock).frequency;
        worst = worst.max(wire.apart(1, 0).abs());
    }
    let status = wire.nodes[1].port.status(&wire.nodes[1].clock);
    // The median of the delays is about the mean of the jitter on top of the delay.
    let delay = status.path_delay.unwrap();
    assert!((delay - 200_000).abs() < 60_000, "{delay}");
    assert!(worst < 50_000, "{worst}");
    let mean = sum / 100.0;
    assert!((mean + 50_000.0).abs() < 2_000.0, "{mean}");
    // Once the master's gone, it holds the rate it had estimated, not the last that noise pushed it to.
    let before = wire.apart(1, 0);
    wire.nodes[0].up = false;
    wire.run_for(20.0);
    assert_eq!(wire.nodes[1].port.state(), State::Master);
    let drifted = wire.apart(1, 0) - before;
    assert!(drifted.abs() < 40_000, "{drifted}");
}

#[test]
fn a_grandmaster_in_holdover_says_what_its_master_said_of_time() {
    // ptp4l's Announce says nothing of PTP's timescale, and a UTC offset of 37 s.
    let mut node = Node::new(fast(Config::DEFAULT), 2, 0, 0, 0);
    let announce = message_of(L2_ANNOUNCE);
    node.port.receive(&mut node.clock, &announce, 1_000);
    node.port.receive(&mut node.clock, &announce, 2_000_000);
    assert_eq!(node.port.state(), State::Uncalibrated);
    node.port.poll(&mut node.clock, 20_000_000_000);
    assert_eq!(node.port.state(), State::Master);
    let mut buffer = [0; message::MAX_MESSAGE];
    let tx = node.port.transmit(&node.clock, 20_000_000_000, &mut buffer).unwrap();
    let m = message::parse(&buffer[..tx.length]).unwrap();
    let Body::Announce(a) = m.body else { panic!() };
    assert_eq!(m.header.flags & message::FLAG_PTP_TIMESCALE, 0);
    assert_eq!(a.utc_offset, 37);
    assert_eq!(a.grandmaster, [2; 8]);
    // A clock that's never had a master says it's on PTP's timescale.
    let mut alone = Node::new(fast(Config::DEFAULT), 3, 0, 0, 0);
    alone.port.poll(&mut alone.clock, 20_000_000_000);
    let tx = alone.port.transmit(&alone.clock, 20_000_000_000, &mut buffer).unwrap();
    let m = message::parse(&buffer[..tx.length]).unwrap();
    assert_ne!(m.header.flags & message::FLAG_PTP_TIMESCALE, 0);
}

#[test]
fn of_equals_the_lower_identity_masters_and_others_wait_for_two_announces() {
    let mut wire = Wire::new(
        vec![
            Node::new(fast(Config::DEFAULT), 9, 0, 0, EPOCH),
            Node::new(fast(Config::DEFAULT), 4, 0, 0, EPOCH + 1_000),
            Node::new(fast(Config::DEFAULT), 7, 0, 0, EPOCH + 2_000),
        ],
        20_000,
        0,
    );
    // Before anyone's announce timer runs out, everyone listens.
    wire.run_for(2.0);
    assert!(wire.nodes.iter().all(|n| n.port.state() == State::Listening));
    wire.run_for(20.0);
    assert_eq!(wire.nodes[1].port.state(), State::Master);
    assert_eq!(wire.nodes[0].port.state(), State::Slave);
    assert_eq!(wire.nodes[2].port.state(), State::Slave);
    assert!(wire.apart(0, 1).abs() < STEP && wire.apart(2, 1).abs() < STEP);
}

#[test]
fn one_announce_is_not_enough_to_follow() {
    let mut listener = Node::new(fast(Config::DEFAULT), 2, 0, 0, 0);
    let mut buffer = [0; message::MAX_MESSAGE];
    let mut master = Node::new(
        fast(Config {
            priority1: 1,
            ..Config::DEFAULT
        }),
        1,
        0,
        0,
        EPOCH,
    );
    // The master's timer runs out first, and it announces.
    master.port.poll(&mut master.clock, 3_100_000_000);
    let tx = master.port.transmit(&master.clock, 3_100_000_000, &mut buffer).unwrap();
    assert_eq!(tx.kind, message::ANNOUNCE);
    listener.port.receive(&mut listener.clock, &buffer[..tx.length], 1_000);
    assert_eq!(listener.port.state(), State::Listening);
    listener.port.receive(&mut listener.clock, &buffer[..tx.length], 2_000);
    assert_eq!(listener.port.state(), State::Uncalibrated);
}

#[test]
fn a_delay_resp_for_another_port_is_ignored() {
    let master = fast(Config {
        priority1: 100,
        ..Config::DEFAULT
    });
    let mut wire = Wire::new(
        vec![
            Node::new(master, 1, 0, 0, EPOCH),
            Node::new(fast(Config::DEFAULT), 2, 0, 0, EPOCH),
        ],
        30_000,
        0,
    );
    wire.run_for(5.0);
    let before = wire.nodes[1].port.status(&wire.nodes[1].clock);
    assert!(before.delay_responses > 0);
    // The master's answer to someone else, with the slave's sequence number.
    let mut buffer = [0; message::MAX_MESSAGE];
    let node = &mut wire.nodes[1];
    let now = node.local(wire.t);
    let mut tx = None;
    for _ in 0..1000 {
        if let Some(sent) = node.port.transmit(&node.clock, now + 1_000_000_000, &mut buffer)
            && sent.kind == message::DELAY_REQ
        {
            tx = Some(sent);
            break;
        }
    }
    let request = message::parse(&buffer[..tx.unwrap().length]).unwrap();
    node.port.transmitted(&node.clock, now);
    let mut header = request.header;
    header.kind = message::DELAY_RESP;
    header.source = PortIdentity { clock: [1; 8], port: 1 };
    let body = Body::DelayResp {
        receive: Timestamp::from_nanos(EPOCH),
        requesting: PortIdentity { clock: [3; 8], port: 1 },
    };
    let length = message::write(&header, &body, &mut buffer);
    node.port.receive(&mut node.clock, &buffer[..length], now + 1);
    let after = node.port.status(&node.clock);
    assert_eq!(after.delay_responses, before.delay_responses);
    assert_eq!(after.path_delay, before.path_delay);
}

#[test]
fn messages_from_another_domain_or_profile_are_not_heard() {
    for other in [
        Config {
            domain: 1,
            priority1: 1,
            ..fast(Config::DEFAULT)
        },
        Config {
            priority1: 1,
            ..fast(Config::GPTP)
        },
    ] {
        let mut wire = Wire::new(
            vec![
                Node::new(other, 1, 0, 0, EPOCH),
                Node::new(fast(Config::DEFAULT), 2, 0, 0, 0),
            ],
            10_000,
            0,
        );
        wire.run_for(10.0);
        assert_eq!(wire.nodes[1].port.state(), State::Master);
    }
}

#[test]
fn gptp_measures_the_link_and_its_rate_and_follows() {
    // 802.1AS's 800 ns would take a neighbour this far away for a cable longer than any.
    let near = Config {
        neighbor_prop_delay_thresh: 100_000,
        ..Config::GPTP
    };
    let gm = Config { priority1: 100, ..near };
    let mut wire = Wire::new(
        vec![
            Node::new(gm, 1, 0, 0, EPOCH),
            Node::new(near, 2, 100_000, 123_456_789, 0),
        ],
        25_000,
        0,
    );
    wire.run_for(30.0);
    for node in &wire.nodes {
        let status = node.port.status(&node.clock);
        assert!(status.as_capable);
        let delay = status.path_delay.unwrap();
        assert!((delay - 25_000).abs() <= STEP, "{delay}");
        assert!(status.pdelay_responses > 20);
    }
    assert_eq!(wire.nodes[0].port.state(), State::Master);
    assert_eq!(wire.nodes[1].port.state(), State::Slave);
    // The grandmaster's rate over the slave's local clock, which is 100 ppm fast.
    let slave = &wire.nodes[1];
    let ratio = slave.port.status(&slave.clock).neighbor_rate_ratio;
    assert!((ratio - 1.0 / 1.0001).abs() < 1e-6, "{ratio}");
    assert!(wire.apart(1, 0).abs() < STEP, "{}", wire.apart(1, 0));
}

#[test]
fn gptp_needs_a_neighbour_that_answers_and_is_near() {
    // A neighbour further than the threshold isn't asCapable, so nothing's sent it and nothing it says counts.
    let gm = Config {
        priority1: 100,
        ..Config::GPTP
    };
    let near = Config {
        neighbor_prop_delay_thresh: 800,
        ..Config::GPTP
    };
    let mut wire = Wire::new(
        vec![
            Node::new(
                Config {
                    neighbor_prop_delay_thresh: 800,
                    ..gm
                },
                1,
                0,
                0,
                EPOCH,
            ),
            Node::new(near, 2, 0, 0, 0),
        ],
        25_000,
        0,
    );
    wire.run_for(10.0);
    assert!(wire.nodes.iter().all(|n| !n.port.status(&n.clock).as_capable));
    assert_eq!(wire.nodes[1].port.state(), State::Master);
    // And a slave whose neighbour stops answering loses it.
    let far_enough = Config {
        neighbor_prop_delay_thresh: 100_000,
        ..Config::GPTP
    };
    let gm = Config {
        priority1: 100,
        ..far_enough
    };
    let mut wire = Wire::new(
        vec![Node::new(gm, 1, 0, 0, EPOCH), Node::new(far_enough, 2, 0, 0, 0)],
        25_000,
        0,
    );
    wire.run_for(10.0);
    assert!(wire.nodes[1].port.status(&wire.nodes[1].clock).as_capable);
    wire.nodes[0].up = false;
    wire.run_for(6.0);
    assert!(!wire.nodes[1].port.status(&wire.nodes[1].clock).as_capable);
}

#[test]
fn e2e_and_p2p_are_not_mixed() {
    let p2p = Config {
        delay: DelayMechanism::P2P,
        priority1: 100,
        ..fast(Config::DEFAULT)
    };
    let mut wire = Wire::new(
        vec![
            Node::new(p2p, 1, 0, 0, EPOCH),
            Node::new(fast(Config::DEFAULT), 2, 0, 0, 0),
        ],
        10_000,
        0,
    );
    wire.run_for(10.0);
    // The E2E slave's Delay_Req goes unanswered by a P2P master, so it never knows the delay to correct by.
    let slave = &wire.nodes[1];
    assert_eq!(slave.port.state(), State::Uncalibrated);
    assert_eq!(slave.port.status(&slave.clock).path_delay, None);
}

// A master and a neighbour written by hand, for what the simulated wire never does: corrections from
// transparent clocks on the way, Sync's origin left rough for its Follow_Up to say exactly, and a neighbour that
// takes its time to answer on a clock of its own rate.

fn ptp4l_header(kind: u8, sequence: u16, correction_ns: i64, flags: u16, sdo: u8) -> message::Header {
    message::Header {
        sdo,
        kind,
        version: message::VERSION,
        length: 0,
        domain: 0,
        flags,
        correction: correction_ns << 16,
        source: PortIdentity {
            clock: PTP4L_L2,
            port: 1,
        },
        sequence,
        log_interval: -3,
    }
}

fn deliver(node: &mut Node, header: &message::Header, body: &Body, local: i64) {
    let mut buffer = [0; message::MAX_MESSAGE];
    let length = message::write(header, body, &mut buffer);
    node.port.receive(&mut node.clock, &buffer[..length], local);
}

#[test]
fn corrections_on_the_way_are_taken_off_and_a_two_step_sync_waits_for_its_follow_up() {
    let mut slave = Node::new(fast(Config::DEFAULT), 2, 0, 0, 0);
    let announce = message_of(L2_ANNOUNCE);
    slave.port.receive(&mut slave.clock, &announce, 1);
    slave.port.receive(&mut slave.clock, &announce, 2);
    assert_eq!(slave.port.state(), State::Uncalibrated);
    let delay = 30_000;
    // Transparent clocks held the Sync for 7 us, said in its correction and its Follow_Up's, and the Delay_Req
    // for 3 us, which the Delay_Resp's says.
    let (sync_residence, follow_up_residence, request_residence) = (2_000, 5_000, 3_000);
    let mut buffer = [0; message::MAX_MESSAGE];
    for round in 1..100u16 {
        let t = i64::from(round) * 125_000_000;
        let arrival = t + delay + sync_residence + follow_up_residence;
        let sync = ptp4l_header(message::SYNC, round, sync_residence, message::FLAG_TWO_STEP, 0);
        // A two-step Sync's own origin is only roughly when it went: here, not at all.
        deliver(
            &mut slave,
            &sync,
            &Body::Sync {
                origin: Timestamp::default(),
            },
            arrival,
        );
        let follow_up = ptp4l_header(message::FOLLOW_UP, round, follow_up_residence, 0, 0);
        let precise = Body::FollowUp {
            precise_origin: Timestamp::from_nanos(EPOCH + t),
            info: None,
        };
        deliver(&mut slave, &follow_up, &precise, arrival + 1_000);
        let now = arrival + 2_000;
        slave.port.poll(&mut slave.clock, now);
        while let Some(tx) = slave.port.transmit(&slave.clock, now, &mut buffer) {
            slave.port.transmitted(&slave.clock, now);
            let request = message::parse(&buffer[..tx.length]).unwrap();
            assert_eq!(request.header.kind, message::DELAY_REQ);
            let response = ptp4l_header(message::DELAY_RESP, request.header.sequence, request_residence, 0, 0);
            let body = Body::DelayResp {
                receive: Timestamp::from_nanos(EPOCH + now + delay + request_residence),
                requesting: request.header.source,
            };
            deliver(&mut slave, &response, &body, now + 2 * delay);
        }
        let status = slave.port.status(&slave.clock);
        if let Some(offset) = status.offset {
            // The first offset, before anything's been stepped: the slave's clock reads its local time, and the
            // master's is the epoch on, so it's that far behind, exactly, and the delay is the wire's alone.
            assert_eq!(offset, -EPOCH);
            assert_eq!(status.path_delay, Some(delay));
            return;
        }
    }
    panic!("no offset");
}

#[test]
fn a_slow_neighbour_on_a_fast_clock_is_measured_by_its_rate() {
    let config = Config {
        neighbor_prop_delay_thresh: 1_000_000,
        ..Config::GPTP
    };
    let mut node = Node::new(config, 2, 0, 0, 0);
    let delay = 20_000;
    // The neighbour's clock runs 100 ppm fast, and it takes 10 ms of it to answer.
    let neighbour = |local: i64| local + local / 10_000;
    let turnaround = 10_000_000;
    let mut buffer = [0; message::MAX_MESSAGE];
    for exchange in 1..8 {
        let t1 = exchange * 1_000_000_000;
        node.port.poll(&mut node.clock, t1);
        let tx = loop {
            let tx = node.port.transmit(&node.clock, t1, &mut buffer).unwrap();
            if tx.kind == message::PDELAY_REQ {
                break tx;
            }
        };
        node.port.transmitted(&node.clock, t1);
        let request = message::parse(&buffer[..tx.length]).unwrap();
        let t2 = neighbour(t1 + delay);
        let t3 = t2 + turnaround;
        // When it left, by the local clock, and when it got here.
        let t4 = t3 * 10_000 / 10_001 + delay;
        let sequence = request.header.sequence;
        let requesting = request.header.source;
        let resp = ptp4l_header(message::PDELAY_RESP, sequence, 0, message::FLAG_TWO_STEP, 1);
        let body = Body::PdelayResp {
            request_receipt: Timestamp::from_nanos(t2),
            requesting,
        };
        deliver(&mut node, &resp, &body, t4);
        let follow_up = ptp4l_header(message::PDELAY_RESP_FOLLOW_UP, sequence, 0, 0, 1);
        let body = Body::PdelayRespFollowUp {
            response_origin: Timestamp::from_nanos(t3),
            requesting,
        };
        deliver(&mut node, &follow_up, &body, t4 + 1);
    }
    let status = node.port.status(&node.clock);
    assert!(
        (status.neighbor_rate_ratio - 1.0001).abs() < 1e-7,
        "{}",
        status.neighbor_rate_ratio
    );
    let measured = status.path_delay.unwrap();
    assert!((measured - delay).abs() < 10, "{measured}");
    assert!(status.as_capable);
}
