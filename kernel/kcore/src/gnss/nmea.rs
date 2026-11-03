//! NMEA 0183, a byte at a time: `$`, a talker and a type, fields between commas, `*`, two hex digits of the
//! exclusive or of everything between, and a line's end. At most 82 characters in all, as the standard says.
//! A sentence that's too long, broken off by another `$`, or has a byte that's no part of one, is dropped
//! and counted, and so is one whose checksum is missing or wrong, as Zephyr's `gnss_nmea0183` does.
//!
//! Four types are understood: GGA and RMC, which between them make a fix, GSV, the satellites in view, and
//! GSA, the dilutions of precision. A fix is only told of once a GGA and an RMC of the same time have both
//! come, in either order, as neither has all of it: GGA has the altitude and quality, RMC the date, speed and
//! course. Zephyr's NMEA driver publishes at each RMC with whatever GGA came last, which may be a second
//! old; pairing them by time is what this does instead. An RMC that says `V`, void, or a mode of `N` means no
//! fix, whatever its GGA said. Any talker is taken: `GP`, `GL`, `GA`, `GB`, `BD`, `GQ`, `GI`, and `GN` for
//! several at once.

use super::{Event, FixQuality, FixStatus, GnssData, Satellite, Satellites, System, Utc};

/// The longest sentence the standard has, `$` and line end included.
pub const MAX_SENTENCE: usize = 82;
/// What's between `$` and the line's end: the rest, less those three.
const MAX_BODY: usize = MAX_SENTENCE - 3;
const MAX_FIELDS: usize = 24;

/// What's been made of the stream.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Stats {
    /// Sentences whose checksum was right, understood or not.
    pub sentences: u32,
    pub checksum_errors: u32,
    /// Longer than [`MAX_SENTENCE`].
    pub too_long: u32,
    /// Broken off, without a checksum, with a byte no sentence has, or with fields that make no sense.
    pub malformed: u32,
    /// Of a type not understood here.
    pub ignored: u32,
    /// A GSV out of its order, so that its set was thrown away.
    pub gsv_out_of_order: u32,
}

/// GSA's: what kind of fix, from which satellites, and how good their geometry is.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Dop {
    /// 1 for none, 2 for 2D, 3 for 3D.
    pub fix_type: u8,
    pub used: [u16; 12],
    pub used_count: u8,
    /// Thousandths, as the others.
    pub pdop: u32,
    pub hdop: u32,
    pub vdop: u32,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Framing {
    /// Waiting for a `$`.
    Idle,
    /// In a sentence, with this much of it in the buffer.
    Body,
}

/// What a GGA brings to a fix.
#[derive(Clone, Copy, Debug)]
struct Gga {
    time: u32,
    altitude: i32,
    geoid_separation: i32,
    satellites: u16,
    hdop: u32,
    quality: FixQuality,
}

/// What an RMC brings to a fix.
#[derive(Clone, Copy, Debug)]
struct Rmc {
    time: u32,
    valid: bool,
    latitude: i64,
    longitude: i64,
    speed: u32,
    bearing: u32,
    utc: Utc,
}

/// A set of GSV sentences coming in.
#[derive(Clone, Copy, Debug)]
struct GsvSet {
    talker: [u8; 2],
    total: u8,
    /// The number of the next one wanted, or 0 for none until a first.
    next: u8,
    satellites: Satellites,
}

pub struct Parser {
    framing: Framing,
    buffer: [u8; MAX_BODY],
    length: usize,
    stats: Stats,
    gga: Option<Gga>,
    rmc: Option<Rmc>,
    data: GnssData,
    gsv: GsvSet,
    satellites: Satellites,
    dop: Dop,
}

impl Parser {
    pub const fn new() -> Self {
        Self {
            framing: Framing::Idle,
            buffer: [0; MAX_BODY],
            length: 0,
            stats: Stats {
                sentences: 0,
                checksum_errors: 0,
                too_long: 0,
                malformed: 0,
                ignored: 0,
                gsv_out_of_order: 0,
            },
            gga: None,
            rmc: None,
            data: GnssData {
                nav: super::NavData {
                    latitude: 0,
                    longitude: 0,
                    bearing: 0,
                    speed: 0,
                    altitude: 0,
                },
                info: super::Info {
                    satellites: 0,
                    hdop: 0,
                    geoid_separation: 0,
                    fix_status: FixStatus::NoFix,
                    fix_quality: FixQuality::Invalid,
                },
                utc: Utc {
                    hour: 0,
                    minute: 0,
                    millisecond: 0,
                    month_day: 0,
                    month: 0,
                    century_year: 0,
                },
            },
            gsv: GsvSet {
                talker: [0; 2],
                total: 0,
                next: 0,
                satellites: Satellites::new(),
            },
            satellites: Satellites::new(),
            dop: Dop {
                fix_type: 0,
                used: [0; 12],
                used_count: 0,
                pdop: 0,
                hdop: 0,
                vdop: 0,
            },
        }
    }

    pub fn stats(&self) -> &Stats {
        &self.stats
    }

    /// The last fix made of a GGA and an RMC.
    pub fn data(&self) -> &GnssData {
        &self.data
    }

    /// The last whole set of GSV sentences, of one talker.
    pub fn satellites(&self) -> &Satellites {
        &self.satellites
    }

    pub fn dop(&self) -> &Dop {
        &self.dop
    }

    /// Takes the next byte.
    pub fn push(&mut self, byte: u8) -> Option<Event> {
        match (self.framing, byte) {
            (Framing::Body, b'$') | (Framing::Idle, b'$') => {
                if self.framing == Framing::Body {
                    self.stats.malformed += 1;
                }
                self.framing = Framing::Body;
                self.length = 0;
                None
            }
            (Framing::Idle, _) => None,
            (Framing::Body, b'\r' | b'\n') => {
                self.framing = Framing::Idle;
                self.end()
            }
            (Framing::Body, 0x20..=0x7e) => {
                if self.length == MAX_BODY {
                    self.stats.too_long += 1;
                    self.framing = Framing::Idle;
                    return None;
                }
                self.buffer[self.length] = byte;
                self.length += 1;
                None
            }
            (Framing::Body, _) => {
                self.stats.malformed += 1;
                self.framing = Framing::Idle;
                None
            }
        }
    }

    fn end(&mut self) -> Option<Event> {
        let length = self.length;
        let line = self.buffer;
        let line = &line[..length];
        let Some(star) = line.len().checked_sub(3).filter(|&at| line[at] == b'*') else {
            self.stats.malformed += 1;
            return None;
        };
        let (Some(high), Some(low)) = (hex(line[star + 1]), hex(line[star + 2])) else {
            self.stats.malformed += 1;
            return None;
        };
        let body = &line[..star];
        if body.iter().fold(0, |sum, byte| sum ^ byte) != (high << 4 | low) {
            self.stats.checksum_errors += 1;
            return None;
        }
        self.stats.sentences += 1;
        let mut fields = [&[][..]; MAX_FIELDS];
        let mut count = 0;
        for field in body.split(|&byte| byte == b',') {
            if count == MAX_FIELDS {
                self.stats.malformed += 1;
                return None;
            }
            fields[count] = field;
            count += 1;
        }
        let fields = &fields[..count];
        let address = fields[0];
        if address.len() != 5 {
            self.stats.ignored += 1;
            return None;
        }
        let talker = [address[0], address[1]];
        let result = match &address[2..] {
            b"GGA" => self.gga(fields),
            b"RMC" => self.rmc(fields),
            b"GSV" => self.gsv(talker, fields),
            b"GSA" => self.gsa(fields),
            _ => {
                self.stats.ignored += 1;
                return None;
            }
        };
        match result {
            Ok(event) => event,
            Err(Malformed) => {
                self.stats.malformed += 1;
                None
            }
        }
    }

    fn gga(&mut self, fields: &[&[u8]]) -> Result<Option<Event>, Malformed> {
        if fields.len() < 15 {
            return Err(Malformed);
        }
        let time = time_of_day(fields[1])?;
        let quality = match fields[6] {
            b"0" => FixQuality::Invalid,
            b"1" => FixQuality::GnssSps,
            b"2" => FixQuality::Dgnss,
            b"3" => FixQuality::GnssPps,
            b"4" => FixQuality::Rtk,
            b"5" => FixQuality::FloatRtk,
            b"6" => FixQuality::Estimated,
            _ => return Err(Malformed),
        };
        let fixed = quality != FixQuality::Invalid;
        // Where it is comes from RMC, but GGA's has to make sense too.
        if fixed {
            angle(fields[2], fields[3], b'N', b'S', 90)?;
            angle(fields[4], fields[5], b'E', b'W', 180)?;
        }
        let optional = |field: &[u8], places| {
            if field.is_empty() && !fixed {
                Ok(0)
            } else {
                decimal(field, places).ok_or(Malformed)
            }
        };
        let satellites = u16::try_from(optional(fields[7], 0)?).map_err(|_| Malformed)?;
        let hdop = u32::try_from(optional(fields[8], 3)?).map_err(|_| Malformed)?;
        let altitude = i32::try_from(optional(fields[9], 3)?).map_err(|_| Malformed)?;
        let geoid_separation = i32::try_from(optional(fields[11], 3)?).map_err(|_| Malformed)?;
        self.gga = Some(Gga {
            time,
            altitude,
            geoid_separation,
            satellites,
            hdop,
            quality,
        });
        Ok(self.pair())
    }

    fn rmc(&mut self, fields: &[&[u8]]) -> Result<Option<Event>, Malformed> {
        if fields.len() < 12 {
            return Err(Malformed);
        }
        let time = time_of_day(fields[1])?;
        let mut valid = match fields[2] {
            b"A" => true,
            b"V" => false,
            _ => return Err(Malformed),
        };
        // NMEA 2.3 and later add a mode, where `N` is no fix too.
        if fields.get(12).is_some_and(|mode| *mode == b"N") {
            valid = false;
        }
        let date = fields[9];
        if date.len() != 6 || !date.iter().all(u8::is_ascii_digit) {
            return Err(Malformed);
        }
        let pair = |at: usize| (date[at] - b'0') * 10 + (date[at + 1] - b'0');
        let (month_day, month, century_year) = (pair(0), pair(2), pair(4));
        if !(1..=31).contains(&month_day) || !(1..=12).contains(&month) {
            return Err(Malformed);
        }
        let (mut latitude, mut longitude, mut speed, mut bearing) = (0, 0, 0, 0);
        if valid {
            latitude = angle(fields[3], fields[4], b'N', b'S', 90)?;
            longitude = angle(fields[5], fields[6], b'E', b'W', 180)?;
            // Knots to millimetres a second: a knot is 1852 m an hour.
            let knots = decimal(fields[7], 3).ok_or(Malformed)?;
            speed = knots
                .checked_mul(1852)
                .and_then(|speed| u32::try_from(speed / 3600).ok())
                .ok_or(Malformed)?;
            bearing = if fields[8].is_empty() {
                0
            } else {
                u32::try_from(decimal(fields[8], 3).ok_or(Malformed)?).map_err(|_| Malformed)?
            };
        }
        self.rmc = Some(Rmc {
            time,
            valid,
            latitude,
            longitude,
            speed,
            bearing,
            utc: Utc {
                hour: (time / 3_600_000) as u8,
                minute: (time / 60_000 % 60) as u8,
                millisecond: (time % 60_000) as u16,
                month_day,
                month,
                century_year,
            },
        });
        Ok(self.pair())
    }

    /// A fix, once a GGA and an RMC of the same time are both there.
    fn pair(&mut self) -> Option<Event> {
        let (gga, rmc) = (self.gga?, self.rmc?);
        if gga.time != rmc.time {
            return None;
        }
        self.gga = None;
        self.rmc = None;
        let fixed = rmc.valid && gga.quality != FixQuality::Invalid;
        let data = &mut self.data;
        data.utc = rmc.utc;
        data.info.satellites = gga.satellites;
        data.info.hdop = gga.hdop;
        data.info.geoid_separation = gga.geoid_separation;
        if fixed {
            data.nav = super::NavData {
                latitude: rmc.latitude,
                longitude: rmc.longitude,
                bearing: rmc.bearing,
                speed: rmc.speed,
                altitude: gga.altitude,
            };
            data.info.fix_quality = gga.quality;
            data.info.fix_status = match gga.quality {
                FixQuality::Dgnss | FixQuality::Rtk | FixQuality::FloatRtk => FixStatus::DgnssFix,
                FixQuality::Estimated => FixStatus::EstimatedFix,
                _ => FixStatus::GnssFix,
            };
        } else {
            data.nav = super::NavData::default();
            data.info.fix_quality = FixQuality::Invalid;
            data.info.fix_status = FixStatus::NoFix;
        }
        Some(Event::Data)
    }

    fn gsv(&mut self, talker: [u8; 2], fields: &[&[u8]]) -> Result<Option<Event>, Malformed> {
        if fields.len() < 4 {
            return Err(Malformed);
        }
        let number = |field: &[u8]| {
            decimal(field, 0)
                .and_then(|value| u8::try_from(value).ok())
                .ok_or(Malformed)
        };
        let (total, index) = (number(fields[1])?, number(fields[2])?);
        if total == 0 || index == 0 || index > total {
            return Err(Malformed);
        }
        if index == 1 {
            self.gsv = GsvSet {
                talker,
                total,
                next: 1,
                satellites: Satellites::new(),
            };
        } else if self.gsv.next != index || self.gsv.talker != talker || self.gsv.total != total {
            // A sentence lost, or one from another set: all of this one is in doubt.
            self.stats.gsv_out_of_order += 1;
            self.gsv.next = 0;
            return Ok(None);
        }
        // Four fields a satellite, and NMEA 4.10's signal ID after them if there's one left over.
        for group in fields[4..].chunks(4) {
            if group.len() < 4 {
                break;
            }
            if group[0].is_empty() {
                continue;
            }
            let prn = decimal(group[0], 0)
                .and_then(|value| u16::try_from(value).ok())
                .ok_or(Malformed)?;
            let field = |field: &[u8]| {
                if field.is_empty() {
                    Ok(0)
                } else {
                    decimal(field, 0).ok_or(Malformed)
                }
            };
            let elevation = u8::try_from(field(group[1])?).map_err(|_| Malformed)?;
            let azimuth = u16::try_from(field(group[2])?).map_err(|_| Malformed)?;
            let snr = u8::try_from(field(group[3])?).map_err(|_| Malformed)?;
            let (system, prn) = system_of(talker, prn);
            self.gsv.satellites.push(Satellite {
                prn,
                snr,
                elevation,
                azimuth,
                system,
                tracked: !group[3].is_empty(),
            });
        }
        if index < total {
            self.gsv.next = index + 1;
            return Ok(None);
        }
        self.gsv.next = 0;
        self.satellites = self.gsv.satellites;
        Ok(Some(Event::Satellites))
    }

    fn gsa(&mut self, fields: &[&[u8]]) -> Result<Option<Event>, Malformed> {
        if fields.len() < 18 {
            return Err(Malformed);
        }
        let fix_type = match fields[2] {
            b"1" => 1,
            b"2" => 2,
            b"3" => 3,
            _ => return Err(Malformed),
        };
        let mut dop = Dop {
            fix_type,
            ..Dop::default()
        };
        for field in &fields[3..15] {
            if field.is_empty() {
                continue;
            }
            let prn = decimal(field, 0)
                .and_then(|value| u16::try_from(value).ok())
                .ok_or(Malformed)?;
            dop.used[usize::from(dop.used_count)] = prn;
            dop.used_count += 1;
        }
        let thousandths = |field: &[u8]| {
            if field.is_empty() {
                Ok(0)
            } else {
                decimal(field, 3)
                    .and_then(|value| u32::try_from(value).ok())
                    .ok_or(Malformed)
            }
        };
        dop.pdop = thousandths(fields[15])?;
        dop.hdop = thousandths(fields[16])?;
        dop.vdop = thousandths(fields[17])?;
        self.dop = dop;
        Ok(Some(Event::Dop))
    }
}

impl Default for Parser {
    fn default() -> Self {
        Self::new()
    }
}

/// A field that can't be what its sentence says it is.
struct Malformed;

fn hex(digit: u8) -> Option<u8> {
    match digit {
        b'0'..=b'9' => Some(digit - b'0'),
        b'A'..=b'F' => Some(digit - b'A' + 10),
        b'a'..=b'f' => Some(digit - b'a' + 10),
        _ => None,
    }
}

/// A decimal number, scaled up by `places` digits: `decimal(b"-12.5", 3)` is -12500. Digits past those are
/// dropped. There's no floating point, which some boards don't have.
pub fn decimal(text: &[u8], places: u32) -> Option<i64> {
    let (negative, digits) = match text.split_first() {
        Some((b'-', rest)) => (true, rest),
        Some((b'+', rest)) => (false, rest),
        _ => (false, text),
    };
    let mut value: i64 = 0;
    let mut point = false;
    let mut fraction = 0;
    let mut any = false;
    for &character in digits {
        match character {
            b'0'..=b'9' => {
                any = true;
                if point {
                    if fraction == places {
                        continue;
                    }
                    fraction += 1;
                }
                value = value.checked_mul(10)?.checked_add(i64::from(character - b'0'))?;
            }
            b'.' if !point => point = true,
            _ => return None,
        }
    }
    if !any {
        return None;
    }
    value = value.checked_mul(10i64.checked_pow(places - fraction)?)?;
    Some(if negative { -value } else { value })
}

/// `hhmmss` or `hhmmss.sss`, as milliseconds into the day.
fn time_of_day(field: &[u8]) -> Result<u32, Malformed> {
    if field.len() < 6 || field[..6].iter().any(|digit| !digit.is_ascii_digit()) {
        return Err(Malformed);
    }
    let value = decimal(field, 3).ok_or(Malformed)?;
    let (hours, minutes, milliseconds) = (value / 10_000_000, value / 100_000 % 100, value % 100_000);
    if hours > 23 || minutes > 59 || milliseconds > 60_999 {
        return Err(Malformed);
    }
    Ok((hours * 3_600_000 + minutes * 60_000 + milliseconds) as u32)
}

/// `ddmm.mmmm` or `dddmm.mmmm` and its hemisphere, as nanodegrees, negative to the south or west.
fn angle(field: &[u8], hemisphere: &[u8], positive: u8, negative: u8, most: i64) -> Result<i64, Malformed> {
    // Minutes to seven places, which is about a centimetre.
    let value = decimal(field, 7).ok_or(Malformed)?;
    if value < 0 {
        return Err(Malformed);
    }
    let (degrees, minutes) = (value / 1_000_000_000, value % 1_000_000_000);
    if degrees > most || minutes >= 600_000_000 {
        return Err(Malformed);
    }
    let nanodegrees = degrees * 1_000_000_000 + minutes * 100 / 60;
    match hemisphere {
        [sign] if *sign == positive => Ok(nanodegrees),
        [sign] if *sign == negative => Ok(-nanodegrees),
        _ => Err(Malformed),
    }
}

/// Which system a satellite is of, by the talker that told of it, and its number in that system. NMEA's
/// numbers for GPS's talker run on past GPS's own: 33 to 64 are SBAS, which is SBAS's 120 to 151, and 193
/// to 202 QZSS. A `GN` talker goes by the same ranges, with 65 to 96 GLONASS.
fn system_of(talker: [u8; 2], prn: u16) -> (System, u16) {
    match &talker {
        b"GL" => (System::Glonass, prn),
        b"GA" => (System::Galileo, prn),
        b"GB" | b"BD" => (System::Beidou, prn),
        b"GQ" => (System::Qzss, prn),
        b"GI" => (System::Irnss, prn),
        _ => match prn {
            33..=64 => (System::Sbas, prn + 87),
            65..=96 => (System::Glonass, prn),
            193..=202 => (System::Qzss, prn),
            _ => (System::Gps, prn),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec::Vec;

    // The examples everyone quotes, from Dale DePriest's NMEA pages and the NMEA FAQ. Their checksums were
    // worked out again before trusting them.
    const GGA: &[u8] = b"$GPGGA,123519,4807.038,N,01131.000,E,1,08,0.9,545.4,M,46.9,M,,*47\r\n";
    const RMC: &[u8] = b"$GPRMC,123519,A,4807.038,N,01131.000,E,022.4,084.4,230394,003.1,W*6A\r\n";
    const GSA: &[u8] = b"$GPGSA,A,3,04,05,,09,12,,,24,,,,,2.5,1.3,2.1*39\r\n";
    const GSV1: &[u8] = b"$GPGSV,2,1,08,01,40,083,46,02,17,308,41,12,07,344,39,14,22,228,45*75\r\n";
    // The examples in u-blox's M8 protocol description, which are of two different times.
    const M8_RMC: &[u8] = b"$GPRMC,083559.00,A,4717.11437,N,00833.91522,E,0.004,77.52,091202,,,A*57\r\n";
    const M8_GGA: &[u8] = b"$GPGGA,092725.00,4717.11399,N,00833.91590,E,1,08,1.01,499.6,M,48.0,M,,*5B\r\n";

    fn feed(parser: &mut Parser, bytes: &[u8]) -> Vec<Event> {
        bytes.iter().filter_map(|byte| parser.push(*byte)).collect()
    }

    /// Makes a sentence of a body, with its checksum.
    fn sentence(body: &str) -> Vec<u8> {
        let sum = body.bytes().fold(0, |sum, byte| sum ^ byte);
        std::format!("${body}*{sum:02X}\r\n").into_bytes()
    }

    #[test]
    fn the_published_gga_and_rmc_make_one_fix() {
        let mut parser = Parser::new();
        assert_eq!(feed(&mut parser, GGA), []);
        assert_eq!(feed(&mut parser, RMC), [Event::Data]);
        let data = parser.data();
        assert_eq!(data.nav.latitude, 48_117_300_000);
        assert_eq!(data.nav.longitude, 11_516_666_666);
        assert_eq!(data.nav.altitude, 545_400);
        assert_eq!(data.nav.bearing, 84_400);
        // 22.4 knots.
        assert_eq!(data.nav.speed, 11_523);
        assert_eq!(data.info.satellites, 8);
        assert_eq!(data.info.hdop, 900);
        assert_eq!(data.info.geoid_separation, 46_900);
        assert_eq!(data.info.fix_status, FixStatus::GnssFix);
        assert_eq!(data.info.fix_quality, FixQuality::GnssSps);
        assert_eq!(
            data.utc,
            Utc {
                hour: 12,
                minute: 35,
                millisecond: 19_000,
                month_day: 23,
                month: 3,
                century_year: 94
            }
        );
        assert_eq!(parser.stats().sentences, 2);
    }

    #[test]
    fn u_blox_examples_are_taken_but_make_no_fix_together() {
        let mut parser = Parser::new();
        assert_eq!(feed(&mut parser, M8_RMC), []);
        assert_eq!(feed(&mut parser, M8_GGA), []);
        assert_eq!(parser.stats().sentences, 2);
        assert_eq!(parser.stats().malformed, 0);
        // The RMC's still waiting for a GGA of its own time.
        let gga = sentence("GPGGA,083559.00,4717.11437,N,00833.91522,E,1,08,1.01,499.6,M,48.0,M,,");
        assert_eq!(feed(&mut parser, &gga), [Event::Data]);
        let data = parser.data();
        assert_eq!(data.nav.latitude, 47_285_239_500);
        assert_eq!(data.nav.longitude, 8_565_253_666);
        assert_eq!(data.nav.altitude, 499_600);
        assert_eq!(data.nav.bearing, 77_520);
        assert_eq!(data.info.hdop, 1010);
        assert_eq!(data.utc.millisecond, 59_000);
        assert_eq!((data.utc.month_day, data.utc.month, data.utc.century_year), (9, 12, 2));
    }

    #[test]
    fn south_and_west_are_negative_and_either_order_will_do() {
        let mut parser = Parser::new();
        let rmc = sentence("GNRMC,083559.00,A,4717.11437,S,00833.91522,W,0.004,77.52,091202,,,A");
        let gga = sentence("GNGGA,083559.00,4717.11437,S,00833.91522,W,1,08,1.01,499.6,M,48.0,M,,");
        assert_eq!(feed(&mut parser, &rmc), []);
        assert_eq!(feed(&mut parser, &gga), [Event::Data]);
        let data = parser.data();
        assert_eq!(data.nav.latitude, -47_285_239_500);
        assert_eq!(data.nav.longitude, -8_565_253_666);
    }

    #[test]
    fn a_gga_and_rmc_of_different_times_are_no_fix() {
        let mut parser = Parser::new();
        feed(&mut parser, GGA);
        let later = sentence("GPRMC,123520,A,4807.038,N,01131.000,E,022.4,084.4,230394,003.1,W");
        assert_eq!(feed(&mut parser, &later), []);
        let gga = sentence("GPGGA,123520,4807.038,N,01131.000,E,1,08,0.9,545.4,M,46.9,M,,");
        assert_eq!(feed(&mut parser, &gga), [Event::Data]);
        assert_eq!(parser.data().utc.millisecond, 20_000);
    }

    #[test]
    fn void_is_no_fix_whatever_else_it_says() {
        let mut parser = Parser::new();
        feed(&mut parser, GGA);
        let void = sentence("GPRMC,123519,V,4807.038,N,01131.000,E,022.4,084.4,230394,003.1,W");
        assert_eq!(feed(&mut parser, &void), [Event::Data]);
        assert_eq!(parser.data().info.fix_status, FixStatus::NoFix);
        assert_eq!(parser.data().nav.latitude, 0);
        // And a mode of N, with A for its status.
        feed(&mut parser, GGA);
        let none = sentence("GPRMC,123519,A,4807.038,N,01131.000,E,022.4,084.4,230394,003.1,W,N");
        assert_eq!(feed(&mut parser, &none), [Event::Data]);
        assert_eq!(parser.data().info.fix_status, FixStatus::NoFix);
        // A receiver with nothing yet leaves the fields empty.
        let empty_gga = sentence("GPGGA,000001,,,,,0,00,,,M,,M,,");
        let empty_rmc = sentence("GPRMC,000001,V,,,,,,,010180,,,N");
        feed(&mut parser, &empty_gga);
        assert_eq!(feed(&mut parser, &empty_rmc), [Event::Data]);
        assert_eq!(parser.data().info.fix_quality, FixQuality::Invalid);
        assert_eq!(parser.stats().malformed, 0);
    }

    #[test]
    fn corrections_say_so() {
        let mut parser = Parser::new();
        feed(
            &mut parser,
            &sentence("GPGGA,123519,4807.038,N,01131.000,E,2,08,0.9,545.4,M,46.9,M,1.0,0031"),
        );
        feed(&mut parser, RMC);
        assert_eq!(parser.data().info.fix_status, FixStatus::DgnssFix);
        assert_eq!(parser.data().info.fix_quality, FixQuality::Dgnss);
    }

    #[test]
    fn a_wrong_checksum_or_none_is_dropped() {
        let mut parser = Parser::new();
        let mut wrong = GGA.to_vec();
        wrong[10] = b'9';
        assert_eq!(feed(&mut parser, &wrong), []);
        assert_eq!(parser.stats().checksum_errors, 1);
        assert_eq!(feed(&mut parser, b"$GPGGA,123519,4807.038,N\r\n"), []);
        assert_eq!(parser.stats().malformed, 1);
        assert_eq!(feed(&mut parser, RMC), []);
        assert_eq!(parser.stats().sentences, 1);
        // Lower case hex is still hex.
        feed(
            &mut parser,
            b"$GPRMC,123519,A,4807.038,N,01131.000,E,022.4,084.4,230394,003.1,W*6a\r\n",
        );
        assert_eq!(parser.stats().checksum_errors, 1);
        assert_eq!(parser.stats().sentences, 2);
    }

    #[test]
    fn too_long_is_dropped_and_what_follows_is_taken() {
        let mut parser = Parser::new();
        let mut long = std::vec![b'$'];
        long.extend(core::iter::repeat_n(b'A', MAX_BODY + 1));
        long.extend_from_slice(b"\r\n");
        assert_eq!(feed(&mut parser, &long), []);
        assert_eq!(parser.stats().too_long, 1);
        // The longest there can be still goes.
        let body = std::format!("GPTXT,{}", "x".repeat(MAX_BODY - 3 - 6));
        let longest = sentence(&body);
        assert_eq!(longest.len(), MAX_SENTENCE);
        feed(&mut parser, &longest);
        assert_eq!(parser.stats().too_long, 1);
        assert_eq!(parser.stats().ignored, 1);
    }

    #[test]
    fn broken_off_by_another_sentence_or_by_garbage() {
        let mut parser = Parser::new();
        let mut stream = b"$GPGGA,1235".to_vec();
        stream.extend_from_slice(GGA);
        stream.extend_from_slice(b"\x00\xff$GPR\x01MC");
        stream.extend_from_slice(RMC);
        assert_eq!(feed(&mut parser, &stream), [Event::Data]);
        assert_eq!(parser.stats().malformed, 2);
    }

    #[test]
    fn gsa_says_how_good_the_geometry_is() {
        let mut parser = Parser::new();
        assert_eq!(feed(&mut parser, GSA), [Event::Dop]);
        let dop = parser.dop();
        assert_eq!(dop.fix_type, 3);
        assert_eq!(&dop.used[..usize::from(dop.used_count)], &[4, 5, 9, 12, 24]);
        assert_eq!((dop.pdop, dop.hdop, dop.vdop), (2500, 1300, 2100));
        // NMEA 4.11's system ID on the end changes nothing.
        let with_system = sentence("GNGSA,A,3,80,71,73,79,69,,,,,,,,1.83,1.09,1.47,2");
        assert_eq!(feed(&mut parser, &with_system), [Event::Dop]);
        assert_eq!(parser.dop().used_count, 5);
    }

    #[test]
    fn gsv_sets_are_put_together_in_order() {
        let mut parser = Parser::new();
        assert_eq!(feed(&mut parser, GSV1), []);
        let second = sentence("GPGSV,2,2,08,15,20,100,30,40,10,200,,193,50,050,44,20,05,010,");
        assert_eq!(feed(&mut parser, &second), [Event::Satellites]);
        let list = parser.satellites().as_slice();
        assert_eq!(list.len(), 8);
        assert_eq!(
            list[0],
            Satellite {
                prn: 1,
                snr: 46,
                elevation: 40,
                azimuth: 83,
                system: System::Gps,
                tracked: true
            }
        );
        assert_eq!(
            (list[5].system, list[5].prn, list[5].tracked),
            (System::Sbas, 127, false)
        );
        assert_eq!((list[6].system, list[6].prn), (System::Qzss, 193));
        assert!(!list[7].tracked);
    }

    #[test]
    fn a_gsv_out_of_order_throws_away_its_set() {
        let mut parser = Parser::new();
        let third = sentence("GPGSV,3,3,09,15,20,100,30");
        let second = sentence("GPGSV,3,2,09,16,20,100,30,17,20,100,30,18,20,100,30,19,20,100,30");
        feed(&mut parser, GSV1);
        assert_eq!(feed(&mut parser, &third), []);
        assert_eq!(parser.stats().gsv_out_of_order, 1);
        // Nor does what was missed make it whole again.
        assert_eq!(feed(&mut parser, &second), []);
        assert_eq!(feed(&mut parser, &third), []);
        assert_eq!(parser.stats().gsv_out_of_order, 3);
        // Another talker's in the middle of one is another set, too.
        let first = sentence("GPGSV,2,1,05,01,40,083,46,02,17,308,41,12,07,344,39,14,22,228,45");
        let glonass = sentence("GLGSV,2,2,05,65,10,100,20");
        feed(&mut parser, &first);
        assert_eq!(feed(&mut parser, &glonass), []);
        assert_eq!(parser.stats().gsv_out_of_order, 4);
        // A set of one from another talker is fine, with its system.
        let alone = sentence("GAGSV,1,1,02,02,40,083,46,07,17,308,41,0");
        assert_eq!(feed(&mut parser, &alone), [Event::Satellites]);
        assert_eq!(parser.satellites().as_slice()[1].system, System::Galileo);
        assert_eq!(parser.satellites().as_slice().len(), 2);
    }

    #[test]
    fn decimals_come_to_integers() {
        assert_eq!(decimal(b"-12.5", 3), Some(-12_500));
        assert_eq!(decimal(b"0.0049", 3), Some(4));
        assert_eq!(decimal(b"7", 2), Some(700));
        assert_eq!(decimal(b"", 2), None);
        assert_eq!(decimal(b".", 2), None);
        assert_eq!(decimal(b"1.2.3", 2), None);
        assert_eq!(decimal(b"99999999999999999999", 0), None);
    }

    #[test]
    fn fields_that_cant_be_are_refused() {
        let mut parser = Parser::new();
        for body in [
            "GPGGA,123519,4807.038,X,01131.000,E,1,08,0.9,545.4,M,46.9,M,,",
            "GPGGA,123519,9107.038,N,01131.000,E,1,08,0.9,545.4,M,46.9,M,,",
            "GPGGA,123519,4860.000,N,01131.000,E,1,08,0.9,545.4,M,46.9,M,,",
            "GPGGA,253519,4807.038,N,01131.000,E,1,08,0.9,545.4,M,46.9,M,,",
            "GPGGA,123519,4807.038,N,01131.000,E,9,08,0.9,545.4,M,46.9,M,,",
            "GPRMC,123519,A,4807.038,N,01131.000,E,022.4,084.4,231394,003.1,W",
            "GPRMC,123519,Q,4807.038,N,01131.000,E,022.4,084.4,230394,003.1,W",
            "GPGSV,2,3,08,01,40,083,46",
            "GPGSA,A,7,04,05,,09,12,,,24,,,,,2.5,1.3,2.1",
            "GPGGA,123519",
        ] {
            assert_eq!(feed(&mut parser, &sentence(body)), [], "{body}");
        }
        assert_eq!(parser.stats().malformed, 10);
    }

    #[test]
    fn nonsense_never_panics() {
        let mut parser = Parser::new();
        let mut state = 0x1234_5678u32;
        let alphabet = b"$*,.0123456789ABCDEFGNPRSVMW-\r\n";
        for _ in 0..200_000 {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            let byte = if state & 0x100 == 0 {
                alphabet[(state as usize >> 9) % alphabet.len()]
            } else {
                state as u8
            };
            parser.push(byte);
        }
        // Sentences put back together from pieces of real ones, with good checksums and nonsense in them.
        let pieces = [GGA, RMC, GSA, GSV1, M8_GGA, M8_RMC];
        for (index, piece) in pieces.iter().enumerate() {
            let body = core::str::from_utf8(&piece[1..piece.len() - 5]).unwrap();
            for cut in 0..body.len() {
                let other = core::str::from_utf8(&pieces[(index + 1) % pieces.len()][1..]).unwrap();
                let mixed = std::format!("{}{}", &body[..cut], &other[cut.min(other.len() - 5)..other.len() - 5]);
                feed(&mut parser, &sentence(&mixed));
            }
        }
    }
}
