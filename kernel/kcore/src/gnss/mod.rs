//! Satellite navigation receivers, after Zephyr's `gnss` class: a fix with its time, the satellites in
//! view, and functions told of each. What's here is what's pure: the data, NMEA 0183 and u-blox UBX as
//! byte-stream parsers, and [`Receiver`], which takes a stream that may hold both, as a u-blox does with
//! both on, and says what came of each byte.
//!
//! Units are Zephyr's, as integers, as a board may have no FPU: latitude and longitude in nanodegrees,
//! bearing in millidegrees, speed in millimetres a second, altitude in millimetres, dilutions of precision
//! in thousandths.
//!
//! ```ignore
//! let mut gnss = Receiver::new();
//! gnss.on_data(|data| log_fix(data))?;
//! for byte in uart { gnss.push(byte); }
//! ```

pub mod nmea;
pub mod ubx;

/// What a receiver says of its fix, as Zephyr's `gnss_fix_status`.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum FixStatus {
    #[default]
    NoFix,
    GnssFix,
    /// With corrections from elsewhere: SBAS, DGPS, or RTK.
    DgnssFix,
    /// Dead reckoning: not from satellites, or not from them alone.
    EstimatedFix,
}

/// How a fix was had, as Zephyr's `gnss_fix_quality` and NMEA's GGA field 6.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum FixQuality {
    #[default]
    Invalid,
    GnssSps,
    Dgnss,
    GnssPps,
    Rtk,
    FloatRtk,
    Estimated,
}

/// Where it is and how it's moving.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct NavData {
    /// Nanodegrees, north positive.
    pub latitude: i64,
    /// Nanodegrees, east positive.
    pub longitude: i64,
    /// Millidegrees from true north, of the direction of travel.
    pub bearing: u32,
    /// Millimetres a second over the ground.
    pub speed: u32,
    /// Millimetres above mean sea level.
    pub altitude: i32,
}

/// What the fix is worth.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Info {
    /// Satellites used in the fix.
    pub satellites: u16,
    /// Horizontal dilution of precision, in thousandths.
    pub hdop: u32,
    /// Millimetres from the ellipsoid up to mean sea level.
    pub geoid_separation: i32,
    pub fix_status: FixStatus,
    pub fix_quality: FixQuality,
}

/// UTC, as Zephyr's `gnss_time`.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Utc {
    pub hour: u8,
    pub minute: u8,
    /// Into the minute, seconds included: up to 60999 for a leap second.
    pub millisecond: u16,
    pub month_day: u8,
    pub month: u8,
    /// The year within its century.
    pub century_year: u8,
}

/// A fix, as Zephyr's `gnss_data`.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct GnssData {
    pub nav: NavData,
    pub info: Info,
    pub utc: Utc,
}

/// Which constellation a satellite is of.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum System {
    Gps,
    Glonass,
    Galileo,
    Beidou,
    Qzss,
    Irnss,
    Sbas,
}

/// One satellite in view, as Zephyr's `gnss_satellite`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Satellite {
    /// Its number in its own system, as the receiver gives it.
    pub prn: u16,
    /// Carrier to noise, in dB-Hz.
    pub snr: u8,
    /// Degrees above the horizon.
    pub elevation: u8,
    /// Degrees from true north.
    pub azimuth: u16,
    pub system: System,
    /// Whether it's being received, rather than only expected from the almanac.
    pub tracked: bool,
}

impl Satellite {
    pub const NONE: Self = Self {
        prn: 0,
        snr: 0,
        elevation: 0,
        azimuth: 0,
        system: System::Gps,
        tracked: false,
    };
}

/// The most satellites said to be in view at once, per constellation from NMEA, or in all from UBX.
pub const MAX_SATELLITES: usize = 32;

/// A list of satellites, held in place.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Satellites {
    list: [Satellite; MAX_SATELLITES],
    count: usize,
}

impl Satellites {
    pub const fn new() -> Self {
        Self {
            list: [Satellite::NONE; MAX_SATELLITES],
            count: 0,
        }
    }

    pub fn as_slice(&self) -> &[Satellite] {
        &self.list[..self.count]
    }

    pub fn clear(&mut self) {
        self.count = 0;
    }

    /// False, and nothing kept, once it's full.
    pub fn push(&mut self, satellite: Satellite) -> bool {
        let Some(slot) = self.list.get_mut(self.count) else {
            return false;
        };
        *slot = satellite;
        self.count += 1;
        true
    }
}

impl Default for Satellites {
    fn default() -> Self {
        Self::new()
    }
}

/// What a byte finished.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Event {
    /// A fix, in [`Receiver::data`].
    Data,
    /// A list of satellites, in [`Receiver::satellites`].
    Satellites,
    /// GSA's dilutions and the satellites used, in [`Receiver::dop`].
    Dop,
    /// A UBX message was acknowledged, by class and ID.
    Ack(u8, u8),
    /// A UBX message was refused.
    Nak(u8, u8),
    /// A UBX answer to a poll of CFG-RATE.
    Rate(ubx::Rate),
    /// Some other well-formed UBX message, by class and ID.
    OtherUbx(u8, u8),
}

/// What's told of each fix.
pub type DataCallback = fn(&GnssData);
/// What's told of each list of satellites.
pub type SatellitesCallback = fn(&[Satellite]);

/// How many functions can be told of each kind of thing.
pub const MAX_CALLBACKS: usize = 4;

/// All [`MAX_CALLBACKS`] are taken.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct NoRoom;

/// Takes a receiver's stream, whether NMEA, UBX or both, and tells those who asked of each fix and list
/// of satellites. A UBX frame can hold anything, `$` included, so while one's coming nothing goes to the
/// NMEA parser. An NMEA sentence is ASCII, so a UBX sync byte can't be part of one.
pub struct Receiver {
    nmea: nmea::Parser,
    ubx: ubx::Parser,
    data: GnssData,
    satellites: Satellites,
    on_data: [Option<DataCallback>; MAX_CALLBACKS],
    on_satellites: [Option<SatellitesCallback>; MAX_CALLBACKS],
}

impl Receiver {
    pub const fn new() -> Self {
        Self {
            nmea: nmea::Parser::new(),
            ubx: ubx::Parser::new(),
            data: GnssData {
                nav: NavData {
                    latitude: 0,
                    longitude: 0,
                    bearing: 0,
                    speed: 0,
                    altitude: 0,
                },
                info: Info {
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
            satellites: Satellites::new(),
            on_data: [None; MAX_CALLBACKS],
            on_satellites: [None; MAX_CALLBACKS],
        }
    }

    /// Calls `callback` with each fix, NMEA's or UBX's, from whatever calls [`Receiver::push`].
    pub fn on_data(&mut self, callback: DataCallback) -> Result<(), NoRoom> {
        let slot = self.on_data.iter_mut().find(|slot| slot.is_none()).ok_or(NoRoom)?;
        *slot = Some(callback);
        Ok(())
    }

    /// Calls `callback` with each list of satellites: one constellation's, from a set of GSV sentences,
    /// or all of them, from a NAV-SAT.
    pub fn on_satellites(&mut self, callback: SatellitesCallback) -> Result<(), NoRoom> {
        let slot = self
            .on_satellites
            .iter_mut()
            .find(|slot| slot.is_none())
            .ok_or(NoRoom)?;
        *slot = Some(callback);
        Ok(())
    }

    /// The latest fix.
    pub fn data(&self) -> &GnssData {
        &self.data
    }

    /// The latest list of satellites.
    pub fn satellites(&self) -> &[Satellite] {
        self.satellites.as_slice()
    }

    pub fn dop(&self) -> &nmea::Dop {
        self.nmea.dop()
    }

    pub fn nmea_stats(&self) -> &nmea::Stats {
        self.nmea.stats()
    }

    pub fn ubx_stats(&self) -> &ubx::Stats {
        self.ubx.stats()
    }

    /// Takes the next byte of the stream.
    pub fn push(&mut self, byte: u8) -> Option<Event> {
        let in_frame = self.ubx.busy();
        if let Some(message) = self.ubx.push(byte) {
            return self.ubx_message(message);
        }
        if in_frame || self.ubx.busy() {
            return None;
        }
        let event = self.nmea.push(byte)?;
        match event {
            Event::Data => {
                self.data = *self.nmea.data();
                self.tell_data();
            }
            Event::Satellites => {
                self.satellites = *self.nmea.satellites();
                self.tell_satellites();
            }
            _ => {}
        }
        Some(event)
    }

    fn ubx_message(&mut self, message: ubx::Message) -> Option<Event> {
        Some(match message {
            ubx::Message::NavPvt(data) => {
                self.data = data;
                self.tell_data();
                Event::Data
            }
            ubx::Message::NavSat => {
                self.satellites = *self.ubx.satellites();
                self.tell_satellites();
                Event::Satellites
            }
            ubx::Message::Ack(class, id) => Event::Ack(class, id),
            ubx::Message::Nak(class, id) => Event::Nak(class, id),
            ubx::Message::Rate(rate) => Event::Rate(rate),
            ubx::Message::Other(class, id) => Event::OtherUbx(class, id),
        })
    }

    fn tell_data(&self) {
        for callback in self.on_data.iter().flatten() {
            callback(&self.data);
        }
    }

    fn tell_satellites(&self) {
        for callback in self.on_satellites.iter().flatten() {
            callback(self.satellites.as_slice());
        }
    }
}

impl Default for Receiver {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::vec::Vec;

    std::thread_local! {
        static FIXES: RefCell<Vec<GnssData>> = const { RefCell::new(Vec::new()) };
        static LISTS: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) };
    }

    fn fix(data: &GnssData) {
        FIXES.with(|fixes| fixes.borrow_mut().push(*data));
    }

    fn list(satellites: &[Satellite]) {
        LISTS.with(|lists| lists.borrow_mut().push(satellites.len()));
    }

    #[test]
    fn a_mixed_stream_gives_each_parser_its_own() {
        let mut receiver = Receiver::new();
        receiver.on_data(fix).unwrap();
        receiver.on_satellites(list).unwrap();
        let mut stream = Vec::new();
        stream.extend_from_slice(b"$GPGGA,123519,4807.038,N,01131.000,E,1,08,0.9,545.4,M,46.9,M,,*47\r\n");
        // A UBX frame with a dollar sign and a whole sentence's worth of text in its payload, which mustn't
        // be taken for NMEA.
        let mut frame = [0; 128];
        let length = ubx::frame(
            0x0a,
            0x04,
            b"$GPRMC,123519,A,4807.038,N,01131.000,E,022.4,084.4,230394,003.1,W*6A\r\n",
            &mut frame,
        )
        .unwrap();
        stream.extend_from_slice(&frame[..length]);
        stream.extend_from_slice(b"$GPRMC,123519,A,4807.038,N,01131.000,E,022.4,084.4,230394,003.1,W*6A\r\n");
        stream.extend_from_slice(b"$GPGSV,1,1,02,01,40,083,46,02,17,308,*78\r\n");
        let events: Vec<_> = stream.iter().filter_map(|byte| receiver.push(*byte)).collect();
        assert_eq!(events, [Event::OtherUbx(0x0a, 0x04), Event::Data, Event::Satellites]);
        assert_eq!(FIXES.with(|fixes| fixes.borrow().len()), 1);
        assert_eq!(receiver.data().nav.latitude, 48_117_300_000);
        assert_eq!(LISTS.with(|lists| lists.borrow().clone()), [2]);
        assert_eq!(receiver.nmea_stats().checksum_errors, 0);
        assert_eq!(receiver.nmea_stats().malformed, 0);
    }

    #[test]
    fn callbacks_run_out() {
        let mut receiver = Receiver::new();
        for _ in 0..MAX_CALLBACKS {
            receiver.on_data(fix).unwrap();
        }
        assert_eq!(receiver.on_data(fix), Err(NoRoom));
    }
}
