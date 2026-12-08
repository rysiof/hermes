//! Calendar arithmetic: seconds since 1970 to dates and back, leap years included, and the ways of
//! writing a date that clock hardware and FAT use. All of it in UTC: there are no time zones.

/// A date and time. Zephyr's `rtc_time`, without the fields that can be worked out from the rest.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub struct DateTime {
    pub year: u16,
    /// 1 to 12.
    pub month: u8,
    /// 1 to 31.
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
}

/// Why a clock didn't do what was asked.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RtcError {
    /// This hardware can't do that, such as an alarm where it has none.
    NotSupported,
    /// Not a date the calendar has, or from before 1970.
    InvalidTime,
    /// A real date, but beyond what this hardware can hold.
    OutOfRange,
    /// An alarm for a time that has already gone.
    InPast,
    /// The hardware holds something that isn't a date, as when its battery has died.
    TimeUnset,
    /// The bus to the clock failed.
    Io,
}

const SECONDS_PER_DAY: u64 = 86_400;
/// The years this module deals in. FAT and every clock here fit inside.
pub const FIRST_YEAR: u16 = 1970;
pub const LAST_YEAR: u16 = 9999;
const DAYS_BEFORE_1970_FROM_0000_03_01: i64 = 719_468;
const DAYS_PER_ERA: i64 = 146_097;
const YEARS_PER_ERA: i64 = 400;

/// True if `year` has a February 29.
pub const fn is_leap_year(year: u16) -> bool {
    year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400))
}

/// How many days a month has, or 0 if `month` isn't one.
pub const fn days_in_month(year: u16, month: u8) -> u8 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(year) => 29,
        2 => 28,
        _ => 0,
    }
}

/// Counts in years that start in March, so that a leap day is the last day of its year, and the
/// century rules only ever shorten a year's end. That's what makes this a formula rather than a walk.
fn days_since_1970(year: u16, month: u8, day: u8) -> i64 {
    let (month, day) = (i64::from(month), i64::from(day));
    let year = i64::from(year) - i64::from(month <= 2);
    let era = year / YEARS_PER_ERA;
    let year_of_era = year - era * YEARS_PER_ERA;
    let months_since_march = (month + 9) % 12;
    let day_of_year = (153 * months_since_march + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * DAYS_PER_ERA + day_of_era - DAYS_BEFORE_1970_FROM_0000_03_01
}

/// `(year, month, day)` of a day counted from 1970, the inverse of [`days_since_1970`].
fn date_from_days(days: i64) -> (i64, u8, u8) {
    let shifted = days + DAYS_BEFORE_1970_FROM_0000_03_01;
    let era = shifted / DAYS_PER_ERA;
    let day_of_era = shifted - era * DAYS_PER_ERA;
    let year_of_era = (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let months_since_march = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * months_since_march + 2) / 5 + 1;
    let month = if months_since_march < 10 {
        months_since_march + 3
    } else {
        months_since_march - 9
    };
    let year = year_of_era + era * YEARS_PER_ERA + i64::from(month <= 2);
    (year, month as u8, day as u8)
}

impl DateTime {
    pub const fn new(year: u16, month: u8, day: u8, hour: u8, minute: u8, second: u8) -> Self {
        Self {
            year,
            month,
            day,
            hour,
            minute,
            second,
        }
    }

    /// True if the calendar has this date, in the years this module deals in. There are no leap
    /// seconds, as no hardware here counts them.
    pub const fn is_valid(&self) -> bool {
        self.year >= FIRST_YEAR
            && self.year <= LAST_YEAR
            && self.month >= 1
            && self.month <= 12
            && self.day >= 1
            && self.day <= days_in_month(self.year, self.month)
            && self.hour < 24
            && self.minute < 60
            && self.second < 60
    }

    /// Seconds since 1970 began, if this is a valid date.
    pub fn to_unix(&self) -> Option<u64> {
        if !self.is_valid() {
            return None;
        }
        let days = days_since_1970(self.year, self.month, self.day) as u64;
        Some(
            days * SECONDS_PER_DAY + u64::from(self.hour) * 3600 + u64::from(self.minute) * 60 + u64::from(self.second),
        )
    }

    /// The date `seconds` after 1970 began, if that's within the years this module deals in.
    pub fn from_unix(seconds: u64) -> Option<Self> {
        let days = i64::try_from(seconds / SECONDS_PER_DAY).ok()?;
        // Keeps what's multiplied in `date_from_days` small, whatever a broken clock says.
        if days > days_since_1970(LAST_YEAR, 12, 31) {
            return None;
        }
        let (year, month, day) = date_from_days(days);
        let rest = seconds % SECONDS_PER_DAY;
        Some(Self {
            year: year as u16,
            month,
            day,
            hour: (rest / 3600) as u8,
            minute: (rest / 60 % 60) as u8,
            second: (rest % 60) as u8,
        })
    }

    /// The day of the week, with Sunday as 0. 1970-01-01 was a Thursday.
    pub fn weekday(&self) -> u8 {
        ((days_since_1970(self.year, self.month, self.day) + 4) % 7) as u8
    }

    /// As FAT writes them: `(date, time)`. FAT dates run from 1980 to 2107, and its times have only
    /// even seconds, so an odd second is rounded down. `None` is a date FAT can't say.
    pub fn to_fat(&self) -> Option<(u16, u16)> {
        if !self.is_valid() || !(1980..=2107).contains(&self.year) {
            return None;
        }
        let date = (self.year - 1980) << 9 | u16::from(self.month) << 5 | u16::from(self.day);
        let time = u16::from(self.hour) << 11 | u16::from(self.minute) << 5 | u16::from(self.second / 2);
        Some((date, time))
    }

    /// What FAT's `(date, time)` means, if it means anything.
    pub fn from_fat(date: u16, time: u16) -> Option<Self> {
        let parsed = Self {
            year: 1980 + (date >> 9),
            month: (date >> 5 & 0xf) as u8,
            day: (date & 0x1f) as u8,
            hour: (time >> 11) as u8,
            minute: (time >> 5 & 0x3f) as u8,
            second: (time & 0x1f) as u8 * 2,
        };
        parsed.is_valid().then_some(parsed)
    }
}

/// How long until an alarm at `at`, if it's a valid time that hasn't gone yet.
pub fn seconds_until(now: &DateTime, at: &DateTime) -> Result<u64, RtcError> {
    let now = now.to_unix().ok_or(RtcError::TimeUnset)?;
    let at = at.to_unix().ok_or(RtcError::InvalidTime)?;
    if at <= now {
        return Err(RtcError::InPast);
    }
    Ok(at - now)
}

/// Packed decimal: 59 is 0x59.
pub const fn to_bcd(value: u8) -> u8 {
    ((value / 10) << 4) | (value % 10)
}

/// What packed decimal means, unless a digit isn't one.
pub const fn from_bcd(value: u8) -> Option<u8> {
    if value >> 4 > 9 || value & 0xf > 9 {
        None
    } else {
        Some((value >> 4) * 10 + (value & 0xf))
    }
}

/// How an MC146818 writes numbers and hours, which software chooses and firmware may have.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct CmosFormat {
    pub binary: bool,
    pub hours_24: bool,
}

/// The registers of an MC146818, as they are in hardware.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct CmosTime {
    pub second: u8,
    pub minute: u8,
    pub hour: u8,
    /// 1 is Sunday.
    pub weekday: u8,
    pub day: u8,
    pub month: u8,
    pub year: u8,
    pub century: u8,
}

const CMOS_PM: u8 = 0x80;

impl CmosFormat {
    fn encode(self, value: u8) -> u8 {
        if self.binary { value } else { to_bcd(value) }
    }

    fn decode(self, value: u8) -> Option<u8> {
        if self.binary { Some(value) } else { from_bcd(value) }
    }

    /// Registers for a valid time, leaving the format of the chip as it is.
    pub fn to_registers(self, time: &DateTime) -> CmosTime {
        let hour = if self.hours_24 {
            self.encode(time.hour)
        } else {
            let twelve = if time.hour.is_multiple_of(12) {
                12
            } else {
                time.hour % 12
            };
            self.encode(twelve) | if time.hour >= 12 { CMOS_PM } else { 0 }
        };
        CmosTime {
            second: self.encode(time.second),
            minute: self.encode(time.minute),
            hour,
            weekday: self.encode(time.weekday() + 1),
            day: self.encode(time.day),
            month: self.encode(time.month),
            year: self.encode((time.year % 100) as u8),
            century: self.encode((time.year / 100) as u8),
        }
    }

    /// The hour register's form of an hour, for its alarm.
    pub fn hour_register(self, hour: u8) -> u8 {
        self.to_registers(&DateTime::new(2000, 1, 1, hour, 0, 0)).hour
    }

    /// What the registers mean, or `None` if that isn't a date, as with a dead battery.
    pub fn from_registers(self, raw: &CmosTime) -> Option<DateTime> {
        let hour = if self.hours_24 {
            self.decode(raw.hour)?
        } else {
            let twelve = self.decode(raw.hour & !CMOS_PM)?;
            if !(1..=12).contains(&twelve) {
                return None;
            }
            twelve % 12 + if raw.hour & CMOS_PM != 0 { 12 } else { 0 }
        };
        let parsed = DateTime {
            year: u16::from(self.decode(raw.century)?) * 100 + u16::from(self.decode(raw.year)?),
            month: self.decode(raw.month)?,
            day: self.decode(raw.day)?,
            hour,
            minute: self.decode(raw.minute)?,
            second: self.decode(raw.second)?,
        };
        parsed.is_valid().then_some(parsed)
    }
}

/// The MC146818's alarm has no date, so one can't be further off than a day.
pub const CMOS_ALARM_MAX_SECONDS: u64 = SECONDS_PER_DAY - 1;

/// A calendar read as a count of seconds since 1970, as a counter that mustn't run backwards needs it: the time if it
/// is one, and otherwise the count `last` read, rather than zero or anything else that would look like time going
/// back. Zephyr's `counter_cmos` makes whatever it reads into a count.
pub fn count_of(read: Option<DateTime>, last: u64) -> u64 {
    match read.and_then(|time| time.to_unix()) {
        Some(seconds) => seconds,
        None => last,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Rng;

    /// Takes the long way through the calendar, a day at a time, by the rule as it's stated.
    struct Walker {
        year: u16,
        month: u8,
        day: u8,
        weekday: u8,
    }

    fn model_leap(year: u16) -> bool {
        if year.is_multiple_of(400) {
            true
        } else if year.is_multiple_of(100) {
            false
        } else {
            year.is_multiple_of(4)
        }
    }

    impl Walker {
        fn new() -> Self {
            Self {
                year: 1970,
                month: 1,
                day: 1,
                weekday: 4,
            }
        }

        fn month_length(&self) -> u8 {
            [
                31,
                if model_leap(self.year) { 29 } else { 28 },
                31,
                30,
                31,
                30,
                31,
                31,
                30,
                31,
                30,
                31,
            ][usize::from(self.month) - 1]
        }

        fn next(&mut self) {
            self.weekday = (self.weekday + 1) % 7;
            self.day += 1;
            if self.day > self.month_length() {
                self.day = 1;
                self.month += 1;
                if self.month > 12 {
                    self.month = 1;
                    self.year += 1;
                }
            }
        }
    }

    #[test]
    fn every_day_from_1970_to_9999_agrees_with_walking_there() {
        let mut walker = Walker::new();
        let mut days = 0u64;
        while walker.year <= LAST_YEAR {
            let date = DateTime::new(walker.year, walker.month, walker.day, 0, 0, 0);
            assert!(date.is_valid(), "{:?}", date);
            let seconds = days * SECONDS_PER_DAY;
            assert_eq!(date.to_unix(), Some(seconds), "{:?}", date);
            assert_eq!(DateTime::from_unix(seconds), Some(date));
            assert_eq!(date.weekday(), walker.weekday, "{:?}", date);
            assert_eq!(days_in_month(walker.year, walker.month), walker.month_length());
            assert_eq!(is_leap_year(walker.year), model_leap(walker.year));
            days += 1;
            walker.next();
        }
        assert_eq!(days, days_since_1970(LAST_YEAR, 12, 31) as u64 + 1);
        assert_eq!(DateTime::from_unix(days * SECONDS_PER_DAY), None);
        assert_eq!(DateTime::from_unix(u64::MAX), None);
    }

    #[test]
    fn dates_that_catch_out_leap_year_rules() {
        // Each of these from elsewhere, not from this code: `date -u -d @N` gives the same.
        for (date, seconds) in [
            (DateTime::new(1970, 1, 1, 0, 0, 0), 0),
            (DateTime::new(1972, 2, 29, 12, 0, 0), 68_212_800),
            (DateTime::new(2000, 2, 29, 23, 59, 59), 951_868_799),
            (DateTime::new(2000, 3, 1, 0, 0, 0), 951_868_800),
            (DateTime::new(2038, 1, 19, 3, 14, 8), 2_147_483_648),
            (DateTime::new(2100, 3, 1, 0, 0, 0), 4_107_542_400),
            (DateTime::new(2106, 2, 7, 6, 28, 15), 4_294_967_295),
        ] {
            assert_eq!(date.to_unix(), Some(seconds), "{:?}", date);
            assert_eq!(DateTime::from_unix(seconds), Some(date));
        }
        assert!(!DateTime::new(1900, 2, 29, 0, 0, 0).is_valid());
        assert!(!DateTime::new(2100, 2, 29, 0, 0, 0).is_valid());
        assert!(!DateTime::new(2023, 2, 29, 0, 0, 0).is_valid());
        assert!(DateTime::new(2400, 2, 29, 0, 0, 0).is_valid());
        assert!(DateTime::new(2024, 2, 29, 0, 0, 0).is_valid());
    }

    #[test]
    fn what_isnt_a_time_is_refused() {
        for bad in [
            DateTime::new(1969, 12, 31, 23, 59, 59),
            DateTime::new(2024, 0, 1, 0, 0, 0),
            DateTime::new(2024, 13, 1, 0, 0, 0),
            DateTime::new(2024, 1, 0, 0, 0, 0),
            DateTime::new(2024, 4, 31, 0, 0, 0),
            DateTime::new(2024, 1, 1, 24, 0, 0),
            DateTime::new(2024, 1, 1, 0, 60, 0),
            DateTime::new(2024, 1, 1, 0, 0, 60),
            DateTime::new(10000, 1, 1, 0, 0, 0),
        ] {
            assert!(!bad.is_valid(), "{:?}", bad);
            assert_eq!(bad.to_unix(), None);
            assert_eq!(bad.to_fat(), None);
        }
    }

    #[test]
    fn random_times_of_day_survive_the_round_trip() {
        let mut rng = Rng::new(0x7157);
        let last = DateTime::new(LAST_YEAR, 12, 31, 23, 59, 59).to_unix().unwrap();
        for _ in 0..200_000 {
            let seconds = rng.next() % (last + 1);
            let date = DateTime::from_unix(seconds).unwrap();
            assert!(date.is_valid());
            assert_eq!(date.to_unix(), Some(seconds));
            // By hand, from the day it falls on.
            assert_eq!(
                u64::from(date.hour) * 3600 + u64::from(date.minute) * 60 + u64::from(date.second),
                seconds % 86_400
            );
        }
    }

    #[test]
    fn the_order_of_dates_is_the_order_of_time() {
        let mut rng = Rng::new(9);
        for _ in 0..50_000 {
            let (a, b) = (rng.next() % 250_000_000_000, rng.next() % 250_000_000_000);
            let (da, db) = (DateTime::from_unix(a).unwrap(), DateTime::from_unix(b).unwrap());
            assert_eq!(da.cmp(&db), a.cmp(&b));
        }
    }

    #[test]
    fn alarms_are_only_for_the_future() {
        let now = DateTime::new(2024, 2, 28, 23, 59, 59);
        assert_eq!(seconds_until(&now, &DateTime::new(2024, 2, 29, 0, 0, 0)), Ok(1));
        assert_eq!(seconds_until(&now, &DateTime::new(2024, 3, 1, 0, 0, 0)), Ok(86_401));
        assert_eq!(seconds_until(&now, &now), Err(RtcError::InPast));
        assert_eq!(
            seconds_until(&now, &DateTime::new(2020, 1, 1, 0, 0, 0)),
            Err(RtcError::InPast)
        );
        assert_eq!(
            seconds_until(&now, &DateTime::new(2024, 2, 30, 0, 0, 0)),
            Err(RtcError::InvalidTime)
        );
        assert_eq!(
            seconds_until(&DateTime::new(0, 0, 0, 0, 0, 0), &now),
            Err(RtcError::TimeUnset)
        );
    }

    #[test]
    fn a_count_doesnt_go_back_for_a_calendar_that_isnt_one() {
        let time = DateTime::new(2024, 2, 29, 23, 59, 58);
        assert_eq!(count_of(Some(time), 5), 1_709_251_198);
        assert_eq!(count_of(None, 1_709_251_198), 1_709_251_198);
        assert_eq!(count_of(Some(DateTime::new(2024, 2, 30, 0, 0, 0)), 7), 7);
    }

    #[test]
    fn every_two_digit_number_goes_to_bcd_and_back() {
        for value in 0..100 {
            assert_eq!(from_bcd(to_bcd(value)), Some(value));
            assert_eq!(to_bcd(value) >> 4, value / 10);
            assert_eq!(to_bcd(value) & 0xf, value % 10);
        }
        assert_eq!(from_bcd(0x5a), None);
        assert_eq!(from_bcd(0xa5), None);
        assert_eq!(from_bcd(0xff), None);
    }

    #[test]
    fn every_hour_of_every_format_goes_to_the_registers_and_back() {
        let mut rng = Rng::new(1);
        for binary in [false, true] {
            for hours_24 in [false, true] {
                let format = CmosFormat { binary, hours_24 };
                for hour in 0..24 {
                    let seconds = rng.next() % 250_000_000_000;
                    let mut date = DateTime::from_unix(seconds).unwrap();
                    date.hour = hour;
                    assert_eq!(format.from_registers(&format.to_registers(&date)), Some(date));
                }
            }
        }
    }

    #[test]
    fn registers_read_as_the_chip_writes_them() {
        let bcd_24 = CmosFormat {
            binary: false,
            hours_24: true,
        };
        let raw = bcd_24.to_registers(&DateTime::new(2031, 12, 25, 21, 59, 8));
        assert_eq!(
            raw,
            CmosTime {
                second: 0x08,
                minute: 0x59,
                hour: 0x21,
                // A Thursday.
                weekday: 0x05,
                day: 0x25,
                month: 0x12,
                year: 0x31,
                century: 0x20,
            }
        );
        let bcd_12 = CmosFormat {
            binary: false,
            hours_24: false,
        };
        assert_eq!(bcd_12.hour_register(0), 0x12);
        assert_eq!(bcd_12.hour_register(1), 0x01);
        assert_eq!(bcd_12.hour_register(12), 0x92);
        assert_eq!(bcd_12.hour_register(23), 0x91);
        let binary_12 = CmosFormat {
            binary: true,
            hours_24: false,
        };
        assert_eq!(binary_12.hour_register(23), 0x8b);
    }

    #[test]
    fn registers_that_arent_a_date_are_not_believed() {
        let format = CmosFormat {
            binary: false,
            hours_24: true,
        };
        let good = format.to_registers(&DateTime::new(2024, 2, 29, 1, 2, 3));
        assert!(format.from_registers(&good).is_some());
        // What a chip with a dead battery tends to hold.
        let all_ones = CmosTime {
            second: 0xff,
            minute: 0xff,
            hour: 0xff,
            weekday: 0xff,
            day: 0xff,
            month: 0xff,
            year: 0xff,
            century: 0xff,
        };
        assert_eq!(format.from_registers(&all_ones), None);
        assert_eq!(format.from_registers(&CmosTime { second: 0x60, ..good }), None);
        assert_eq!(format.from_registers(&CmosTime { day: 0x30, ..good }), None);
        assert_eq!(format.from_registers(&CmosTime { century: 0x19, ..good }), None);
        let twelve = CmosFormat {
            binary: false,
            hours_24: false,
        };
        assert_eq!(twelve.from_registers(&CmosTime { hour: 0x13, ..good }), None);
        assert_eq!(twelve.from_registers(&CmosTime { hour: 0x00, ..good }), None);
    }

    #[test]
    fn fat_says_every_even_second_from_1980_to_2107() {
        let mut rng = Rng::new(3);
        let (first, last) = (
            DateTime::new(1980, 1, 1, 0, 0, 0).to_unix().unwrap(),
            DateTime::new(2107, 12, 31, 23, 59, 59).to_unix().unwrap(),
        );
        for _ in 0..100_000 {
            let date = DateTime::from_unix(first + rng.next() % (last - first + 1)).unwrap();
            let (fat_date, fat_time) = date.to_fat().unwrap();
            let back = DateTime::from_fat(fat_date, fat_time).unwrap();
            assert_eq!(back.second, date.second & !1);
            assert_eq!(
                DateTime {
                    second: date.second,
                    ..back
                },
                date
            );
        }
        // By the FAT specification's own layout.
        assert_eq!(DateTime::new(1980, 1, 1, 0, 0, 0).to_fat(), Some((0x0021, 0)));
        assert_eq!(
            DateTime::new(2031, 5, 6, 7, 8, 9).to_fat(),
            Some((51 << 9 | 5 << 5 | 6, 7 << 11 | 8 << 5 | 4))
        );
        assert_eq!(DateTime::new(1979, 12, 31, 23, 59, 59).to_fat(), None);
        assert_eq!(DateTime::new(2108, 1, 1, 0, 0, 0).to_fat(), None);
        assert_eq!(DateTime::from_fat(0, 0), None);
        assert_eq!(DateTime::from_fat(2 << 9 | 2 << 5 | 30, 0), None);
    }
}
