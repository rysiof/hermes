//! u-blox's UBX protocol, as in its M8 and later protocol descriptions: `0xb5 0x62`, a class, an ID, a
//! payload's length, little-endian, the payload, and an 8-bit Fletcher checksum of all of it from the class
//! on, `CK_A` then `CK_B`. A frame whose checksum is wrong is dropped and counted, and the parser looks
//! for the next sync after it. A frame broken off takes as much of what follows as its length says with it,
//! as nothing's kept to look back through.
//!
//! Understood: NAV-PVT, which is a whole fix in one, NAV-SAT, the satellites, ACK-ACK and ACK-NAK, and the
//! answer to a poll of CFG-RATE. Everything else that's well formed is said to have come, by class and ID.
//! Made here: CFG-RATE, CFG-MSG, and polls. CFG-VALSET, which the M10 wants instead of the CFG messages, isn't.

use super::{FixQuality, FixStatus, GnssData, Info, NavData, Satellite, Satellites, System, Utc};

pub const SYNC: [u8; 2] = [0xb5, 0x62];

pub const CLASS_NAV: u8 = 0x01;
pub const CLASS_ACK: u8 = 0x05;
pub const CLASS_CFG: u8 = 0x06;
pub const NAV_PVT: u8 = 0x07;
pub const NAV_SAT: u8 = 0x35;
pub const ACK_NAK: u8 = 0x00;
pub const ACK_ACK: u8 = 0x01;
pub const CFG_MSG: u8 = 0x01;
pub const CFG_RATE: u8 = 0x08;

const NAV_PVT_LENGTH: usize = 92;
/// NAV-SAT's header and twelve bytes a satellite, for as many as are kept.
pub const MAX_PAYLOAD: usize = 8 + 12 * super::MAX_SATELLITES;
/// Sync, class, ID, length and checksum.
pub const OVERHEAD: usize = 8;

/// What's been made of the stream.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Stats {
    /// Frames whose checksum was right, understood or not.
    pub frames: u32,
    pub checksum_errors: u32,
    /// With more payload than [`MAX_PAYLOAD`], which aren't kept.
    pub too_long: u32,
    /// Of a length that's wrong for what it says it is.
    pub malformed: u32,
}

/// How often a receiver measures and makes a fix, as CFG-RATE has it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Rate {
    /// Milliseconds between measurements.
    pub measurement_ms: u16,
    /// Measurements to a fix.
    pub cycles: u16,
    /// 0 to keep to UTC's seconds, 1 to GPS's.
    pub time_reference: u16,
}

/// A frame that's been understood.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Message {
    NavPvt(GnssData),
    /// A NAV-SAT, in [`Parser::satellites`].
    NavSat,
    /// What was acknowledged, by class and ID.
    Ack(u8, u8),
    Nak(u8, u8),
    Rate(Rate),
    Other(u8, u8),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum State {
    Sync1,
    Sync2,
    Class,
    Id,
    Length1,
    Length2,
    Payload,
    CkA,
    CkB,
}

pub struct Parser {
    state: State,
    class: u8,
    id: u8,
    length: usize,
    at: usize,
    /// Of what's longer than the buffer: it's still read through, to its checksum, and then dropped.
    skipping: bool,
    ck_a: u8,
    ck_b: u8,
    payload: [u8; MAX_PAYLOAD],
    stats: Stats,
    satellites: Satellites,
}

impl Parser {
    pub const fn new() -> Self {
        Self {
            state: State::Sync1,
            class: 0,
            id: 0,
            length: 0,
            at: 0,
            skipping: false,
            ck_a: 0,
            ck_b: 0,
            payload: [0; MAX_PAYLOAD],
            stats: Stats {
                frames: 0,
                checksum_errors: 0,
                too_long: 0,
                malformed: 0,
            },
            satellites: Satellites::new(),
        }
    }

    pub fn stats(&self) -> &Stats {
        &self.stats
    }

    /// What the last NAV-SAT said.
    pub fn satellites(&self) -> &Satellites {
        &self.satellites
    }

    /// Whether it's in a frame, past its first byte.
    pub fn busy(&self) -> bool {
        self.state != State::Sync1
    }

    fn sum(&mut self, byte: u8) {
        self.ck_a = self.ck_a.wrapping_add(byte);
        self.ck_b = self.ck_b.wrapping_add(self.ck_a);
    }

    /// Takes the next byte.
    pub fn push(&mut self, byte: u8) -> Option<Message> {
        match self.state {
            State::Sync1 => {
                if byte == SYNC[0] {
                    self.state = State::Sync2;
                }
            }
            State::Sync2 => {
                self.state = match byte {
                    _ if byte == SYNC[1] => State::Class,
                    _ if byte == SYNC[0] => State::Sync2,
                    _ => State::Sync1,
                };
                self.ck_a = 0;
                self.ck_b = 0;
            }
            State::Class => {
                self.sum(byte);
                self.class = byte;
                self.state = State::Id;
            }
            State::Id => {
                self.sum(byte);
                self.id = byte;
                self.state = State::Length1;
            }
            State::Length1 => {
                self.sum(byte);
                self.length = usize::from(byte);
                self.state = State::Length2;
            }
            State::Length2 => {
                self.sum(byte);
                self.length |= usize::from(byte) << 8;
                self.at = 0;
                self.skipping = self.length > MAX_PAYLOAD;
                self.state = if self.length == 0 { State::CkA } else { State::Payload };
            }
            State::Payload => {
                self.sum(byte);
                if !self.skipping {
                    self.payload[self.at] = byte;
                }
                self.at += 1;
                if self.at == self.length {
                    self.state = State::CkA;
                }
            }
            State::CkA => {
                if byte != self.ck_a {
                    self.stats.checksum_errors += 1;
                    self.state = State::Sync1;
                } else {
                    self.state = State::CkB;
                }
            }
            State::CkB => {
                self.state = State::Sync1;
                if byte != self.ck_b {
                    self.stats.checksum_errors += 1;
                    return None;
                }
                if self.skipping {
                    self.stats.too_long += 1;
                    return None;
                }
                self.stats.frames += 1;
                let message = self.message();
                if message.is_none() {
                    self.stats.malformed += 1;
                }
                return message;
            }
        }
        None
    }

    fn message(&mut self) -> Option<Message> {
        let payload = &self.payload[..self.length];
        Some(match (self.class, self.id) {
            (CLASS_NAV, NAV_PVT) => Message::NavPvt(nav_pvt(payload)?),
            (CLASS_NAV, NAV_SAT) => {
                self.satellites = nav_sat(payload)?;
                Message::NavSat
            }
            (CLASS_ACK, ACK_ACK | ACK_NAK) => {
                let [class, id] = <[u8; 2]>::try_from(payload).ok()?;
                if self.id == ACK_ACK {
                    Message::Ack(class, id)
                } else {
                    Message::Nak(class, id)
                }
            }
            (CLASS_CFG, CFG_RATE) if payload.len() == 6 => Message::Rate(Rate {
                measurement_ms: u16_at(payload, 0),
                cycles: u16_at(payload, 2),
                time_reference: u16_at(payload, 4),
            }),
            (class, id) => Message::Other(class, id),
        })
    }
}

impl Default for Parser {
    fn default() -> Self {
        Self::new()
    }
}

fn u16_at(payload: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([payload[at], payload[at + 1]])
}

fn i32_at(payload: &[u8], at: usize) -> i32 {
    i32::from_le_bytes([payload[at], payload[at + 1], payload[at + 2], payload[at + 3]])
}

/// NAV-PVT, into Zephyr's terms. A fix is only one if `gnssFixOK` says so, whatever its type: u-blox say a
/// fix without it is outside the limits it's been asked to keep to. NAV-PVT has no HDOP, only position
/// DOP, so that's what's in `hdop`; NAV-DOP has the other.
fn nav_pvt(payload: &[u8]) -> Option<GnssData> {
    if payload.len() != NAV_PVT_LENGTH {
        return None;
    }
    let year = u16_at(payload, 4);
    let (month, day, hour, minute, second) = (payload[6], payload[7], payload[8], payload[9], payload[10]);
    let nano = i32_at(payload, 16);
    let fix_type = payload[20];
    let flags = payload[21];
    let fix_ok = flags & 0x01 != 0;
    let differential = flags & 0x02 != 0;
    let carrier = flags >> 6;
    // Rounding to the nearest millisecond: `nano` can be a little below zero, for the second before.
    let millisecond = (i32::from(second) * 1000 + nano.div_euclid(1_000_000)).clamp(0, 60_999) as u16;
    let (fix_status, fix_quality) = match (fix_ok, fix_type) {
        (false, _) | (true, 0 | 5) => (FixStatus::NoFix, FixQuality::Invalid),
        (true, 1) => (FixStatus::EstimatedFix, FixQuality::Estimated),
        _ => match (carrier, differential) {
            (2, _) => (FixStatus::DgnssFix, FixQuality::Rtk),
            (1, _) => (FixStatus::DgnssFix, FixQuality::FloatRtk),
            (_, true) => (FixStatus::DgnssFix, FixQuality::Dgnss),
            _ => (FixStatus::GnssFix, FixQuality::GnssSps),
        },
    };
    let fixed = fix_status != FixStatus::NoFix;
    let nav = if fixed {
        NavData {
            latitude: i64::from(i32_at(payload, 28)) * 100,
            longitude: i64::from(i32_at(payload, 24)) * 100,
            bearing: (i32_at(payload, 64) / 100).rem_euclid(360_000) as u32,
            speed: i32_at(payload, 60).max(0) as u32,
            altitude: i32_at(payload, 36),
        }
    } else {
        NavData::default()
    };
    let height = i32_at(payload, 32);
    Some(GnssData {
        nav,
        info: Info {
            satellites: u16::from(payload[23]),
            hdop: u32::from(u16_at(payload, 76)) * 10,
            geoid_separation: if fixed {
                height.wrapping_sub(i32_at(payload, 36))
            } else {
                0
            },
            fix_status,
            fix_quality,
        },
        utc: Utc {
            hour,
            minute,
            millisecond,
            month_day: day,
            month,
            century_year: (year % 100) as u8,
        },
    })
}

/// NAV-SAT: a header of eight bytes, then twelve for each satellite. One is tracked once its signal's at
/// least code locked, a quality of 4 or more.
fn nav_sat(payload: &[u8]) -> Option<Satellites> {
    let count = usize::from(*payload.get(5)?);
    if payload.len() != 8 + 12 * count {
        return None;
    }
    let mut satellites = Satellites::new();
    for entry in payload[8..].as_chunks::<12>().0 {
        let system = match entry[0] {
            0 => System::Gps,
            1 => System::Sbas,
            2 => System::Galileo,
            3 => System::Beidou,
            5 => System::Qzss,
            6 => System::Glonass,
            7 => System::Irnss,
            _ => continue,
        };
        let elevation = entry[3] as i8;
        satellites.push(Satellite {
            prn: u16::from(entry[1]),
            snr: entry[2],
            elevation: elevation.max(0) as u8,
            azimuth: u16::from_le_bytes([entry[4], entry[5]]),
            system,
            tracked: entry[8] & 0x07 >= 4,
        });
    }
    Some(satellites)
}

/// Makes a frame in `out`, and says how long it is, or `None` if it doesn't fit.
pub fn frame(class: u8, id: u8, payload: &[u8], out: &mut [u8]) -> Option<usize> {
    let length = u16::try_from(payload.len()).ok()?;
    let total = payload.len() + OVERHEAD;
    let out = out.get_mut(..total)?;
    out[..2].copy_from_slice(&SYNC);
    out[2] = class;
    out[3] = id;
    out[4..6].copy_from_slice(&length.to_le_bytes());
    out[6..6 + payload.len()].copy_from_slice(payload);
    let (mut ck_a, mut ck_b) = (0u8, 0u8);
    for byte in &out[2..6 + payload.len()] {
        ck_a = ck_a.wrapping_add(*byte);
        ck_b = ck_b.wrapping_add(ck_a);
    }
    out[total - 2] = ck_a;
    out[total - 1] = ck_b;
    Some(total)
}

/// Asks for a message of this class and ID, which is a frame of it with nothing in it.
pub fn poll(class: u8, id: u8, out: &mut [u8]) -> Option<usize> {
    frame(class, id, &[], out)
}

/// CFG-RATE, which a receiver acknowledges.
pub fn cfg_rate(rate: Rate, out: &mut [u8]) -> Option<usize> {
    let mut payload = [0; 6];
    payload[..2].copy_from_slice(&rate.measurement_ms.to_le_bytes());
    payload[2..4].copy_from_slice(&rate.cycles.to_le_bytes());
    payload[4..].copy_from_slice(&rate.time_reference.to_le_bytes());
    frame(CLASS_CFG, CFG_RATE, &payload, out)
}

/// CFG-MSG for the port it's sent on: `rate` is how many fixes to one of this message, or 0 for none.
pub fn cfg_msg(class: u8, id: u8, rate: u8, out: &mut [u8]) -> Option<usize> {
    frame(CLASS_CFG, CFG_MSG, &[class, id, rate], out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec::Vec;

    // Made by pyubx2 1.4.1, an implementation of the same protocol description by somebody else, installed in a
    // scratch Python environment: nothing the build needs. `UBXMessage("CFG", "CFG-RATE", SET, measRate=200,
    // navRate=1, timeRef=0).serialize()` and so on, with the NAV-PVT's and NAV-SAT's fields as the tests say.
    // pyubx2 only makes CFG-MSG's form for all six ports, so the short one, for the port it's sent on, is only
    // what pyubx2 reads back as rate 1 of NAV-PVT.
    const CFG_MSG_SHORT: [u8; 11] = [0xb5, 0x62, 0x06, 0x01, 0x03, 0x00, 0x01, 0x07, 0x01, 0x13, 0x51];
    const PYUBX2_CFG_RATE: [u8; 14] = [
        0xb5, 0x62, 0x06, 0x08, 0x06, 0x00, 0xc8, 0x00, 0x01, 0x00, 0x00, 0x00, 0xdd, 0x68,
    ];
    const PYUBX2_POLL_CFG_RATE: [u8; 8] = [0xb5, 0x62, 0x06, 0x08, 0x00, 0x00, 0x0e, 0x30];
    const PYUBX2_ACK_ACK: [u8; 10] = [0xb5, 0x62, 0x05, 0x01, 0x02, 0x00, 0x06, 0x08, 0x16, 0x3f];
    const PYUBX2_ACK_NAK: [u8; 10] = [0xb5, 0x62, 0x05, 0x00, 0x02, 0x00, 0x06, 0x01, 0x0e, 0x33];
    const PYUBX2_NAV_PVT: [u8; 100] = [
        0xb5, 0x62, 0x01, 0x07, 0x5c, 0x00, 0x32, 0xc0, 0x60, 0x0c, 0xea, 0x07, 0x0b, 0x03, 0x09, 0x29, 0x07, 0x07,
        0x14, 0x00, 0x00, 0x00, 0x80, 0xb2, 0xe6, 0x0e, 0x03, 0x01, 0x00, 0x0e, 0x87, 0x9f, 0x21, 0x5a, 0x5c, 0xdd,
        0xd1, 0xeb, 0x44, 0xf7, 0x00, 0x00, 0x28, 0xa0, 0x00, 0x00, 0xdc, 0x05, 0x00, 0x00, 0xc4, 0x09, 0x00, 0x00,
        0x30, 0x02, 0x00, 0x00, 0xf6, 0xe3, 0xff, 0xff, 0x0a, 0x00, 0x00, 0x00, 0x20, 0x1c, 0x00, 0x00, 0x2f, 0x61,
        0xa4, 0x01, 0x2c, 0x01, 0x00, 0x00, 0xf0, 0x49, 0x02, 0x00, 0x84, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x04, 0xca,
    ];
    const PYUBX2_NAV_PVT_NOT_OK: [u8; 100] = [
        0xb5, 0x62, 0x01, 0x07, 0x5c, 0x00, 0x32, 0xc0, 0x60, 0x0c, 0xea, 0x07, 0x0b, 0x03, 0x09, 0x29, 0x07, 0x07,
        0x14, 0x00, 0x00, 0x00, 0x80, 0xb2, 0xe6, 0x0e, 0x03, 0x00, 0x00, 0x0e, 0x87, 0x9f, 0x21, 0x5a, 0x5c, 0xdd,
        0xd1, 0xeb, 0x44, 0xf7, 0x00, 0x00, 0x28, 0xa0, 0x00, 0x00, 0xdc, 0x05, 0x00, 0x00, 0xc4, 0x09, 0x00, 0x00,
        0x30, 0x02, 0x00, 0x00, 0xf6, 0xe3, 0xff, 0xff, 0x0a, 0x00, 0x00, 0x00, 0x20, 0x1c, 0x00, 0x00, 0x2f, 0x61,
        0xa4, 0x01, 0x2c, 0x01, 0x00, 0x00, 0xf0, 0x49, 0x02, 0x00, 0x84, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x03, 0x83,
    ];
    const PYUBX2_NAV_PVT_RTK: [u8; 100] = [
        0xb5, 0x62, 0x01, 0x07, 0x5c, 0x00, 0x32, 0xc0, 0x60, 0x0c, 0xea, 0x07, 0x0b, 0x03, 0x09, 0x29, 0x07, 0x07,
        0x14, 0x00, 0x00, 0x00, 0x80, 0xb2, 0xe6, 0x0e, 0x03, 0x83, 0x00, 0x0e, 0x87, 0x9f, 0x21, 0x5a, 0x5c, 0xdd,
        0xd1, 0xeb, 0x44, 0xf7, 0x00, 0x00, 0x28, 0xa0, 0x00, 0x00, 0xdc, 0x05, 0x00, 0x00, 0xc4, 0x09, 0x00, 0x00,
        0x30, 0x02, 0x00, 0x00, 0xf6, 0xe3, 0xff, 0xff, 0x0a, 0x00, 0x00, 0x00, 0x20, 0x1c, 0x00, 0x00, 0x2f, 0x61,
        0xa4, 0x01, 0x2c, 0x01, 0x00, 0x00, 0xf0, 0x49, 0x02, 0x00, 0x84, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x86, 0xd8,
    ];
    const PYUBX2_NAV_SAT: [u8; 52] = [
        0xb5, 0x62, 0x01, 0x35, 0x2c, 0x00, 0x32, 0xc0, 0x60, 0x0c, 0x01, 0x03, 0x00, 0x00, 0x00, 0x05, 0x2a, 0x3d,
        0x7b, 0x00, 0x00, 0x00, 0x0f, 0x00, 0x00, 0x00, 0x02, 0x0b, 0x23, 0x14, 0x2c, 0x01, 0x00, 0x00, 0x04, 0x00,
        0x00, 0x00, 0x06, 0x02, 0x00, 0xfb, 0x0a, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x3d, 0x33,
    ];

    fn feed(parser: &mut Parser, bytes: &[u8]) -> Vec<Message> {
        bytes.iter().filter_map(|byte| parser.push(*byte)).collect()
    }

    #[test]
    fn what_is_made_is_what_pyubx2_makes() {
        let mut out = [0; 32];
        let rate = Rate {
            measurement_ms: 200,
            cycles: 1,
            time_reference: 0,
        };
        let length = cfg_rate(rate, &mut out).unwrap();
        assert_eq!(&out[..length], &PYUBX2_CFG_RATE);
        let length = cfg_msg(CLASS_NAV, NAV_PVT, 1, &mut out).unwrap();
        assert_eq!(&out[..length], &CFG_MSG_SHORT);
        let length = poll(CLASS_CFG, CFG_RATE, &mut out).unwrap();
        assert_eq!(&out[..length], &PYUBX2_POLL_CFG_RATE);
        assert_eq!(cfg_rate(rate, &mut out[..13]), None);
        // And what's made reads back, as an answer to the poll would.
        assert_eq!(feed(&mut Parser::new(), &PYUBX2_CFG_RATE), [Message::Rate(rate)]);
    }

    #[test]
    fn acknowledgements_say_of_what() {
        let mut parser = Parser::new();
        assert_eq!(feed(&mut parser, &PYUBX2_ACK_ACK), [Message::Ack(CLASS_CFG, CFG_RATE)]);
        assert_eq!(feed(&mut parser, &PYUBX2_ACK_NAK), [Message::Nak(CLASS_CFG, CFG_MSG)]);
        assert_eq!(parser.stats().frames, 2);
    }

    #[test]
    fn pyubx2s_nav_pvt_is_a_fix() {
        let mut parser = Parser::new();
        let [Message::NavPvt(data)] = feed(&mut parser, &PYUBX2_NAV_PVT)[..] else {
            panic!("not a NAV-PVT");
        };
        // lat=-33.8567844 lon=151.2152967, hMSL 41 m, height 63.3 m, 7.2 m/s at 275.5 degrees, which pyubx2's
        // floating point made 27549999 hundred-thousandths, pDOP 1.32, 07.25 s.
        assert_eq!(data.nav.latitude, -33_856_784_400);
        assert_eq!(data.nav.longitude, 151_215_296_700);
        assert_eq!(data.nav.altitude, 41_000);
        assert_eq!(data.nav.speed, 7_200);
        assert_eq!(data.nav.bearing, 275_499);
        assert_eq!(data.info.satellites, 14);
        assert_eq!(data.info.hdop, 1_320);
        assert_eq!(data.info.geoid_separation, 22_300);
        assert_eq!(data.info.fix_status, FixStatus::GnssFix);
        assert_eq!(data.info.fix_quality, FixQuality::GnssSps);
        assert_eq!(
            data.utc,
            Utc {
                hour: 9,
                minute: 41,
                millisecond: 7_250,
                month_day: 3,
                month: 11,
                century_year: 26
            }
        );
        let [Message::NavPvt(data)] = feed(&mut parser, &PYUBX2_NAV_PVT_NOT_OK)[..] else {
            panic!("not a NAV-PVT");
        };
        assert_eq!(data.info.fix_status, FixStatus::NoFix);
        assert_eq!(data.nav, NavData::default());
        let [Message::NavPvt(data)] = feed(&mut parser, &PYUBX2_NAV_PVT_RTK)[..] else {
            panic!("not a NAV-PVT");
        };
        assert_eq!(
            (data.info.fix_status, data.info.fix_quality),
            (FixStatus::DgnssFix, FixQuality::Rtk)
        );
    }

    #[test]
    fn pyubx2s_nav_sat_is_its_satellites() {
        let mut parser = Parser::new();
        assert_eq!(feed(&mut parser, &PYUBX2_NAV_SAT), [Message::NavSat]);
        let list = parser.satellites().as_slice();
        assert_eq!(list.len(), 3);
        assert_eq!(
            list[0],
            Satellite {
                prn: 5,
                snr: 42,
                elevation: 61,
                azimuth: 123,
                system: System::Gps,
                tracked: true
            }
        );
        assert_eq!(
            (list[1].system, list[1].prn, list[1].tracked),
            (System::Galileo, 11, true)
        );
        assert_eq!(
            (list[2].system, list[2].prn, list[2].tracked, list[2].elevation),
            (System::Glonass, 2, false, 0)
        );
    }

    #[test]
    fn a_wrong_checksum_is_dropped_and_the_next_frame_found() {
        let mut parser = Parser::new();
        let mut broken = PYUBX2_ACK_ACK;
        broken[7] ^= 1;
        let mut stream = broken.to_vec();
        stream.extend_from_slice(&PYUBX2_ACK_NAK);
        let mut late = PYUBX2_ACK_ACK;
        late[9] ^= 1;
        stream.extend_from_slice(&late);
        stream.extend_from_slice(&[0xb5, 0xb5, 0x62]);
        stream.extend_from_slice(&PYUBX2_ACK_ACK[2..]);
        assert_eq!(
            feed(&mut parser, &stream),
            [Message::Nak(CLASS_CFG, CFG_MSG), Message::Ack(CLASS_CFG, CFG_RATE)]
        );
        assert_eq!(parser.stats().checksum_errors, 2);
        // Each of the two counts by itself.
        let mut first_only = PYUBX2_ACK_ACK;
        first_only[8] ^= 1;
        assert_eq!(feed(&mut parser, &first_only), []);
        assert_eq!(parser.stats().checksum_errors, 3);
    }

    #[test]
    fn too_long_is_read_through_and_dropped() {
        let mut parser = Parser::new();
        let mut big = std::vec![0; MAX_PAYLOAD + 1 + OVERHEAD];
        let length = frame(0x02, 0x15, &std::vec![0x5a; MAX_PAYLOAD + 1], &mut big).unwrap();
        let mut stream = big[..length].to_vec();
        stream.extend_from_slice(&PYUBX2_ACK_ACK);
        assert_eq!(feed(&mut parser, &stream), [Message::Ack(CLASS_CFG, CFG_RATE)]);
        assert_eq!(parser.stats().too_long, 1);
        // The longest that's kept, with nothing understood in it, is still a frame.
        let length = frame(0x02, 0x15, &std::vec![0x5a; MAX_PAYLOAD], &mut big).unwrap();
        assert_eq!(feed(&mut parser, &big[..length]), [Message::Other(0x02, 0x15)]);
    }

    #[test]
    fn the_wrong_length_for_what_it_says_is_malformed() {
        let mut parser = Parser::new();
        let mut out = [0; 128];
        let length = frame(CLASS_NAV, NAV_PVT, &[0; 91], &mut out).unwrap();
        assert_eq!(feed(&mut parser, &out[..length]), []);
        let length = frame(CLASS_ACK, ACK_ACK, &[6], &mut out).unwrap();
        assert_eq!(feed(&mut parser, &out[..length]), []);
        let length = frame(CLASS_NAV, NAV_SAT, &[0, 0, 0, 0, 0, 2, 0, 0, 1], &mut out).unwrap();
        assert_eq!(feed(&mut parser, &out[..length]), []);
        assert_eq!(parser.stats().malformed, 3);
    }

    #[test]
    fn nonsense_never_panics() {
        let mut parser = Parser::new();
        let mut state = 0x9e37_79b9u32;
        for _ in 0..500_000 {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            // Plenty of syncs, and lengths that fit.
            let byte = match state & 0x7 {
                0 => 0xb5,
                1 => 0x62,
                2 => 0x01,
                _ => (state >> 8) as u8,
            };
            parser.push(byte);
        }
        // Real frames with each byte changed in turn.
        for frame in [&PYUBX2_NAV_PVT[..], &PYUBX2_NAV_SAT[..]] {
            for at in 0..frame.len() {
                let mut damaged = frame.to_vec();
                damaged[at] = damaged[at].wrapping_add(0x41);
                feed(&mut parser, &damaged);
            }
        }
    }
}
