//! TBS Crossfire's serial protocol, CRSF, as between a receiver and a flight controller: 420000 baud,
//! 8N1, not inverted, frames both ways on one pair of wires.
//!
//! | Byte | What |
//! |---|---|
//! | 0 | Address: `0xc8` for a flight controller, which is what receivers send to |
//! | 1 | Length of what follows: type, payload and CRC, 2 to 62 |
//! | 2 | Type |
//! | 3 to n-2 | Payload, big endian where it has numbers, apart from the packed channels |
//! | n-1 | CRC-8 with polynomial 0xd5, DVB-S2's, over type and payload |
//!
//! RC channels packed (0x16) is sixteen channels of 11 bits as SBUS has them. Link statistics (0x14)
//! say how well each end hears the other, and are how a flight controller knows the link is going
//! before it's gone. Telemetry back to the receiver goes the same way, as [`Telemetry`] encodes it,
//! with the flight controller's address first, as Betaflight sends it.

use super::{CHANNELS, Channels, pack11, unpack11};
use crate::crc::crc8;

pub const ADDRESS_FLIGHT_CONTROLLER: u8 = 0xc8;
pub const ADDRESS_RECEIVER: u8 = 0xec;
/// Address, length, and at most 62 more.
pub const MAX_FRAME: usize = 64;
const MIN_LENGTH: u8 = 2;
const MAX_LENGTH: u8 = 62;

pub const TYPE_GPS: u8 = 0x02;
pub const TYPE_BATTERY: u8 = 0x08;
pub const TYPE_LINK_STATISTICS: u8 = 0x14;
pub const TYPE_RC_CHANNELS_PACKED: u8 = 0x16;
pub const TYPE_ATTITUDE: u8 = 0x1e;
pub const TYPE_FLIGHT_MODE: u8 = 0x21;

/// CRC-8/DVB-S2: polynomial 0xd5, from zero, not reflected.
pub fn crc(data: &[u8]) -> u8 {
    crc8(0xd5, 0, false, data)
}

/// How well each end hears the other.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct LinkStatistics {
    /// As dBm below zero, so 40 is -40 dBm.
    pub uplink_rssi_1: u8,
    pub uplink_rssi_2: u8,
    /// Percent of packets that arrived.
    pub uplink_link_quality: u8,
    /// dB.
    pub uplink_snr: i8,
    pub active_antenna: u8,
    pub rf_mode: u8,
    /// An index into the transmitter's table of powers.
    pub uplink_tx_power: u8,
    pub downlink_rssi: u8,
    pub downlink_link_quality: u8,
    pub downlink_snr: i8,
}

impl LinkStatistics {
    const LEN: usize = 10;

    fn decode(payload: &[u8]) -> Option<Self> {
        let p: &[u8; Self::LEN] = payload.try_into().ok()?;
        Some(Self {
            uplink_rssi_1: p[0],
            uplink_rssi_2: p[1],
            uplink_link_quality: p[2],
            uplink_snr: p[3] as i8,
            active_antenna: p[4],
            rf_mode: p[5],
            uplink_tx_power: p[6],
            downlink_rssi: p[7],
            downlink_link_quality: p[8],
            downlink_snr: p[9] as i8,
        })
    }

    fn encode(&self) -> [u8; Self::LEN] {
        [
            self.uplink_rssi_1,
            self.uplink_rssi_2,
            self.uplink_link_quality,
            self.uplink_snr as u8,
            self.active_antenna,
            self.rf_mode,
            self.uplink_tx_power,
            self.downlink_rssi,
            self.downlink_link_quality,
            self.downlink_snr as u8,
        ]
    }
}

/// What a frame said.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Packet {
    /// Sticks and switches, as sent, 172 to 1811 for 988 to 2012 us.
    RcChannels([u16; CHANNELS]),
    LinkStatistics(LinkStatistics),
    /// A good frame of a type that isn't one of those, with its payload.
    Other {
        kind: u8,
        payload: [u8; MAX_FRAME - 4],
        length: u8,
    },
}

impl Packet {
    pub fn channels(&self) -> Option<Channels> {
        match self {
            Packet::RcChannels(ticks) => Some(Channels::from_ticks(ticks)),
            _ => None,
        }
    }

    fn from_frame(kind: u8, payload: &[u8]) -> Option<Self> {
        match kind {
            TYPE_RC_CHANNELS_PACKED => Some(Packet::RcChannels(unpack11(payload.try_into().ok()?))),
            TYPE_LINK_STATISTICS => LinkStatistics::decode(payload).map(Packet::LinkStatistics),
            _ => {
                let mut out = [0; MAX_FRAME - 4];
                out[..payload.len()].copy_from_slice(payload);
                Some(Packet::Other {
                    kind,
                    payload: out,
                    length: payload.len() as u8,
                })
            }
        }
    }
}

/// What's been seen.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Stats {
    /// Good frames, of any type.
    pub frames: u32,
    pub rc_frames: u32,
    pub link_statistics: u32,
    pub crc_errors: u32,
    /// A length that can't be, or a payload the wrong size for its type.
    pub bad_frames: u32,
    /// Bytes thrown away looking for an address.
    pub skipped: u32,
}

/// Takes bytes from the line, and makes packets of the frames sent to `address`.
pub struct Parser {
    address: u8,
    buffer: [u8; MAX_FRAME],
    length: usize,
    stats: Stats,
}

impl Default for Parser {
    fn default() -> Self {
        Self::new()
    }
}

impl Parser {
    /// For a flight controller.
    pub const fn new() -> Self {
        Self::for_address(ADDRESS_FLIGHT_CONTROLLER)
    }

    pub const fn for_address(address: u8) -> Self {
        Self {
            address,
            buffer: [0; MAX_FRAME],
            length: 0,
            stats: Stats {
                frames: 0,
                rc_frames: 0,
                link_statistics: 0,
                crc_errors: 0,
                bad_frames: 0,
                skipped: 0,
            },
        }
    }

    pub fn stats(&self) -> Stats {
        self.stats
    }

    /// The line's been quiet, so what comes next starts a frame.
    pub fn line_idle(&mut self) {
        self.stats.skipped += self.length as u32;
        self.length = 0;
    }

    /// One more byte. Returns a packet if it finished a frame. A frame found inside one that was refused,
    /// as can happen after a damaged length, comes out with the byte after it.
    pub fn push(&mut self, byte: u8) -> Option<Packet> {
        if self.length == MAX_FRAME {
            // Can't happen, as a frame is never longer, but a full buffer must never stop it taking bytes.
            self.drop_front(1);
        }
        self.buffer[self.length] = byte;
        self.length += 1;
        self.take()
    }

    fn drop_front(&mut self, count: usize) {
        self.buffer.copy_within(count..self.length, 0);
        self.length -= count;
    }

    /// Looks at what's at the front: throws away what can't start a frame, and takes a whole one.
    fn take(&mut self) -> Option<Packet> {
        loop {
            if self.length == 0 {
                return None;
            }
            if self.buffer[0] != self.address {
                self.stats.skipped += 1;
                self.drop_front(1);
                continue;
            }
            if self.length < 2 {
                return None;
            }
            let length = self.buffer[1];
            if !(MIN_LENGTH..=MAX_LENGTH).contains(&length) {
                self.stats.bad_frames += 1;
                self.stats.skipped += 1;
                self.drop_front(1);
                continue;
            }
            let end = 2 + usize::from(length);
            if self.length < end {
                return None;
            }
            let body = &self.buffer[2..end - 1];
            if crc(body) != self.buffer[end - 1] {
                self.stats.crc_errors += 1;
                self.stats.skipped += 1;
                self.drop_front(1);
                continue;
            }
            let packet = Packet::from_frame(body[0], &body[1..]);
            self.drop_front(end);
            let Some(packet) = packet else {
                self.stats.bad_frames += 1;
                continue;
            };
            self.stats.frames += 1;
            match packet {
                Packet::RcChannels(_) => self.stats.rc_frames += 1,
                Packet::LinkStatistics(_) => self.stats.link_statistics += 1,
                Packet::Other { .. } => {}
            }
            return Some(packet);
        }
    }
}

/// A frame for the line, made by [`Telemetry`] or [`encode_rc_channels`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Frame {
    bytes: [u8; MAX_FRAME],
    length: usize,
}

impl Frame {
    /// Of `kind`, to `address`. None if the payload is too long for a frame.
    pub fn new(address: u8, kind: u8, payload: &[u8]) -> Option<Self> {
        if payload.len() > usize::from(MAX_LENGTH) - 2 {
            return None;
        }
        let mut bytes = [0; MAX_FRAME];
        bytes[0] = address;
        bytes[1] = payload.len() as u8 + 2;
        bytes[2] = kind;
        bytes[3..3 + payload.len()].copy_from_slice(payload);
        let end = 3 + payload.len();
        bytes[end] = crc(&bytes[2..end]);
        Some(Self { bytes, length: end + 1 })
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes[..self.length]
    }
}

/// What a receiver sends a flight controller, for a simulator or a test.
pub fn encode_rc_channels(ticks: &[u16; CHANNELS]) -> Frame {
    // 22 bytes always fit.
    Frame::new(ADDRESS_FLIGHT_CONTROLLER, TYPE_RC_CHANNELS_PACKED, &pack11(ticks)).unwrap_or(Frame {
        bytes: [0; MAX_FRAME],
        length: 0,
    })
}

pub fn encode_link_statistics(statistics: &LinkStatistics) -> Frame {
    Frame::new(ADDRESS_FLIGHT_CONTROLLER, TYPE_LINK_STATISTICS, &statistics.encode()).unwrap_or(Frame {
        bytes: [0; MAX_FRAME],
        length: 0,
    })
}

/// Telemetry from a flight controller, for the receiver to send down to the transmitter.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Telemetry<'a> {
    /// Degrees times 10^7, km/h times 10, degrees times 100, metres, and how many satellites.
    Gps {
        latitude: i32,
        longitude: i32,
        groundspeed: u16,
        heading: u16,
        altitude_m: i32,
        satellites: u8,
    },
    /// Tenths of a volt, tenths of an ampere, mAh drawn, percent left.
    Battery {
        decivolts: u16,
        deciamps: u16,
        used_mah: u32,
        remaining: u8,
    },
    /// Radians times 10000.
    Attitude { pitch: i16, roll: i16, yaw: i16 },
    /// Text, at most 14 bytes of it, as some transmitters show no more.
    FlightMode(&'a str),
}

impl Telemetry<'_> {
    pub fn encode(&self) -> Option<Frame> {
        let mut payload = [0u8; 16];
        let (kind, length) = match *self {
            Telemetry::Gps {
                latitude,
                longitude,
                groundspeed,
                heading,
                altitude_m,
                satellites,
            } => {
                payload[0..4].copy_from_slice(&latitude.to_be_bytes());
                payload[4..8].copy_from_slice(&longitude.to_be_bytes());
                payload[8..10].copy_from_slice(&groundspeed.to_be_bytes());
                payload[10..12].copy_from_slice(&heading.to_be_bytes());
                // Metres above -1000, which is as low as it goes.
                let altitude = (altitude_m + 1000).clamp(0, i32::from(u16::MAX)) as u16;
                payload[12..14].copy_from_slice(&altitude.to_be_bytes());
                payload[14] = satellites;
                (TYPE_GPS, 15)
            }
            Telemetry::Battery {
                decivolts,
                deciamps,
                used_mah,
                remaining,
            } => {
                payload[0..2].copy_from_slice(&decivolts.to_be_bytes());
                payload[2..4].copy_from_slice(&deciamps.to_be_bytes());
                payload[4..7].copy_from_slice(&used_mah.min(0xff_ffff).to_be_bytes()[1..]);
                payload[7] = remaining;
                (TYPE_BATTERY, 8)
            }
            Telemetry::Attitude { pitch, roll, yaw } => {
                payload[0..2].copy_from_slice(&pitch.to_be_bytes());
                payload[2..4].copy_from_slice(&roll.to_be_bytes());
                payload[4..6].copy_from_slice(&yaw.to_be_bytes());
                (TYPE_ATTITUDE, 6)
            }
            Telemetry::FlightMode(text) => {
                if text.len() > 14 || text.bytes().any(|byte| byte == 0) {
                    return None;
                }
                payload[..text.len()].copy_from_slice(text.as_bytes());
                (TYPE_FLIGHT_MODE, text.len() + 1)
            }
        };
        Frame::new(ADDRESS_FLIGHT_CONTROLLER, kind, &payload[..length])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec::Vec;

    fn ticks(seed: u16) -> [u16; CHANNELS] {
        let mut out = [0; CHANNELS];
        for (index, tick) in out.iter_mut().enumerate() {
            *tick = 172 + (seed * 37 + index as u16 * 101) % 1640;
        }
        out
    }

    fn feed(parser: &mut Parser, bytes: &[u8]) -> Vec<Packet> {
        bytes.iter().filter_map(|byte| parser.push(*byte)).collect()
    }

    #[test]
    fn the_crc_is_dvb_s2s() {
        // The catalogue's check value, of "123456789".
        assert_eq!(crc(b"123456789"), 0xbc);
    }

    /// Link statistics in the order TBS gives the fields: -38 and -37 dBm, 100%, SNR 9, antenna 0, mode 5,
    /// power index 2, downlink -50 dBm at 100% and SNR 7.
    #[test]
    fn link_statistics_are_read_where_they_should_be() {
        let payload = [38, 37, 100, 9, 0, 5, 2, 50, 100, 7];
        let frame = Frame::new(ADDRESS_FLIGHT_CONTROLLER, TYPE_LINK_STATISTICS, &payload).unwrap();
        assert_eq!(&frame.as_bytes()[..3], &[0xc8, 12, 0x14]);
        let packets = feed(&mut Parser::new(), frame.as_bytes());
        let [Packet::LinkStatistics(statistics)] = packets[..] else {
            panic!("{packets:?}")
        };
        assert_eq!(statistics.uplink_rssi_1, 38);
        assert_eq!(statistics.uplink_link_quality, 100);
        assert_eq!(statistics.uplink_snr, 9);
        assert_eq!(statistics.downlink_rssi, 50);
        assert_eq!(statistics.downlink_snr, 7);
        assert_eq!(statistics.encode(), payload);
    }

    #[test]
    fn rc_channels_come_out_as_they_went_in() {
        let mut parser = Parser::new();
        let mut stream = Vec::new();
        for seed in 0..10 {
            stream.extend_from_slice(encode_rc_channels(&ticks(seed)).as_bytes());
        }
        let packets = feed(&mut parser, &stream);
        assert_eq!(packets.len(), 10);
        for (seed, packet) in packets.iter().enumerate() {
            assert_eq!(*packet, Packet::RcChannels(ticks(seed as u16)));
        }
        assert_eq!(encode_rc_channels(&ticks(0)).as_bytes().len(), 26);
        assert_eq!(parser.stats().rc_frames, 10);
        assert_eq!(packets[0].channels().unwrap().get(0), Some(988));
    }

    #[test]
    fn a_bad_crc_is_refused_and_what_follows_is_found() {
        let mut parser = Parser::new();
        let mut bad = encode_rc_channels(&ticks(1)).as_bytes().to_vec();
        *bad.last_mut().unwrap() ^= 1;
        let mut stream = bad;
        stream.extend_from_slice(encode_rc_channels(&ticks(2)).as_bytes());
        let packets = feed(&mut parser, &stream);
        assert_eq!(packets, std::vec![Packet::RcChannels(ticks(2))]);
        assert_eq!(parser.stats().crc_errors, 1);
        // Any damage at all, anywhere in the body, is noticed.
        for at in 2..26 {
            let mut damaged = encode_rc_channels(&ticks(3)).as_bytes().to_vec();
            damaged[at] ^= 0x10;
            let mut parser = Parser::new();
            assert!(
                feed(&mut parser, &damaged)
                    .iter()
                    .all(|packet| *packet != Packet::RcChannels(ticks(3)))
            );
        }
    }

    #[test]
    fn a_length_that_cant_be_is_got_past() {
        let mut parser = Parser::new();
        let mut stream = std::vec![0xc8, 0x7f, 0x16, 0xc8, 0x01];
        stream.extend_from_slice(encode_rc_channels(&ticks(4)).as_bytes());
        // The frame after comes out with its own last byte, not held up waiting for 0x7f bytes of nothing.
        let (last, before) = stream.split_last().unwrap();
        assert!(feed(&mut parser, before).is_empty());
        assert_eq!(parser.push(*last), Some(Packet::RcChannels(ticks(4))));
        assert_eq!(parser.stats().bad_frames, 2);
    }

    #[test]
    fn frames_for_someone_else_are_skipped() {
        let mut parser = Parser::new();
        let frame = Frame::new(0xea, TYPE_RC_CHANNELS_PACKED, &pack11(&ticks(5))).unwrap();
        assert!(feed(&mut parser, frame.as_bytes()).is_empty());
        assert_eq!(parser.stats().frames, 0);
    }

    #[test]
    fn a_payload_the_wrong_size_for_its_type_is_not_a_packet() {
        let mut parser = Parser::new();
        let frame = Frame::new(ADDRESS_FLIGHT_CONTROLLER, TYPE_RC_CHANNELS_PACKED, &[0; 21]).unwrap();
        assert!(feed(&mut parser, frame.as_bytes()).is_empty());
        assert_eq!(parser.stats().bad_frames, 1);
        for length in [9, 11] {
            let frame = Frame::new(ADDRESS_FLIGHT_CONTROLLER, TYPE_LINK_STATISTICS, &[0; 11][..length]).unwrap();
            assert!(feed(&mut parser, frame.as_bytes()).is_empty());
        }
        assert_eq!(parser.stats().bad_frames, 3);
    }

    #[test]
    fn other_types_are_passed_on_whole() {
        let mut parser = Parser::new();
        let frame = Frame::new(ADDRESS_FLIGHT_CONTROLLER, 0x08, &[1, 2, 3, 4, 5, 6, 7, 8]).unwrap();
        let packets = feed(&mut parser, frame.as_bytes());
        let [Packet::Other { kind, payload, length }] = packets[..] else {
            panic!()
        };
        assert_eq!((kind, length), (0x08, 8));
        assert_eq!(&payload[..8], &[1, 2, 3, 4, 5, 6, 7, 8]);
    }

    #[test]
    fn telemetry_is_big_endian_where_tbs_says() {
        let gps = Telemetry::Gps {
            latitude: 473_977_420,
            longitude: 85_455_940,
            groundspeed: 123,
            heading: 9000,
            altitude_m: 488,
            satellites: 11,
        }
        .encode()
        .unwrap();
        let bytes = gps.as_bytes();
        assert_eq!(&bytes[..3], &[0xc8, 17, 0x02]);
        assert_eq!(&bytes[3..7], &473_977_420i32.to_be_bytes());
        assert_eq!(&bytes[15..17], &1488u16.to_be_bytes());
        assert_eq!(bytes[17], 11);
        assert_eq!(bytes[18], crc(&bytes[2..18]));

        let battery = Telemetry::Battery {
            decivolts: 168,
            deciamps: 105,
            used_mah: 0x01_0203,
            remaining: 87,
        }
        .encode()
        .unwrap();
        assert_eq!(&battery.as_bytes()[3..11], &[0, 168, 0, 105, 1, 2, 3, 87]);

        let attitude = Telemetry::Attitude {
            pitch: -1000,
            roll: 2000,
            yaw: 31415,
        }
        .encode()
        .unwrap();
        assert_eq!(&attitude.as_bytes()[3..9], &[0xfc, 0x18, 0x07, 0xd0, 0x7a, 0xb7]);

        let mode = Telemetry::FlightMode("ANGL").encode().unwrap();
        assert_eq!(&mode.as_bytes()[1..8], &[7, 0x21, b'A', b'N', b'G', b'L', 0]);
        assert!(Telemetry::FlightMode("much too long a name").encode().is_none());
    }

    #[test]
    fn what_a_flight_controller_sends_is_read_back_by_a_parser_for_it() {
        // A receiver's parser listens for the flight controller's address, which is what Betaflight sends it.
        let mut parser = Parser::for_address(ADDRESS_FLIGHT_CONTROLLER);
        let frame = Telemetry::Attitude {
            pitch: 1,
            roll: 2,
            yaw: 3,
        }
        .encode()
        .unwrap();
        let packets = feed(&mut parser, frame.as_bytes());
        assert!(matches!(
            packets[..],
            [Packet::Other {
                kind: TYPE_ATTITUDE,
                length: 6,
                ..
            }]
        ));
    }

    #[test]
    fn nonsense_never_panics() {
        let mut parser = Parser::new();
        let mut state = 0x8765_4321u32;
        for _ in 0..100_000 {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            let byte = if state.is_multiple_of(5) {
                ADDRESS_FLIGHT_CONTROLLER
            } else {
                state as u8
            };
            let _ = parser.push(byte);
        }
    }
}
