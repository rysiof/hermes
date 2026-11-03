//! Time arithmetic, after Zephyr's `lib/utils/timeutil.c`: civil dates to seconds and back over the whole
//! range of `i64` years that matter, timespecs that can't overflow unnoticed, and working out one clock from
//! another. `calendar` is for what an RTC holds, which is a date after 1970: this one has signs.

/// A date, by the proleptic Gregorian calendar, in UTC.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Civil {
    pub year: i64,
    /// 1 to 12.
    pub month: u8,
    /// 1 to 31.
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
}

const SECONDS_PER_DAY: i64 = 86_400;

// Hinnant's algorithms: a year starting in March puts the leap day last, and 400 years are always the same.
const fn days_from_civil(year: i64, month: u8, day: u8) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year.rem_euclid(400);
    let shifted_month = (month as i64 + 9) % 12;
    let day_of_year = (153 * shifted_month + 2) / 5 + day as i64 - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// Seconds since 1970 of a date, which may be before it. The fields aren't checked: `Civil::is_valid` does.
pub const fn timegm(date: &Civil) -> i64 {
    days_from_civil(date.year, date.month, date.day) * SECONDS_PER_DAY
        + date.hour as i64 * 3600
        + date.minute as i64 * 60
        + date.second as i64
}

/// The date of a number of seconds since 1970.
pub const fn gmtime(seconds: i64) -> Civil {
    let days = seconds.div_euclid(SECONDS_PER_DAY) + 719_468;
    let in_day = seconds.rem_euclid(SECONDS_PER_DAY);
    let era = days.div_euclid(146_097);
    let day_of_era = days.rem_euclid(146_097);
    let year_of_era = (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    };
    let year = year_of_era + era * 400 + if month <= 2 { 1 } else { 0 };
    Civil {
        year,
        month: month as u8,
        day: day as u8,
        hour: (in_day / 3600) as u8,
        minute: (in_day / 60 % 60) as u8,
        second: (in_day % 60) as u8,
    }
}

impl Civil {
    pub const fn is_valid(&self) -> bool {
        let leap = self.year % 4 == 0 && (self.year % 100 != 0 || self.year % 400 == 0);
        let days = match self.month {
            1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
            4 | 6 | 9 | 11 => 30,
            2 if leap => 29,
            2 => 28,
            _ => return false,
        };
        self.day >= 1 && self.day <= days && self.hour < 24 && self.minute < 60 && self.second < 60
    }

    /// Days since Sunday, of 0 to 6.
    pub const fn weekday(&self) -> u8 {
        (days_from_civil(self.year, self.month, self.day) + 4).rem_euclid(7) as u8
    }
}

const NANOS_PER_SECOND: i64 = 1_000_000_000;

/// A span or a point in time. Normal form has `0 <= nanos < 1e9`, with the sign in `seconds`, as in Zephyr's
/// `timespec_normalize`.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Default)]
pub struct Timespec {
    pub seconds: i64,
    pub nanos: i64,
}

impl Timespec {
    /// Puts any pair in normal form, or says that it won't fit.
    pub const fn normalized(seconds: i64, nanos: i64) -> Option<Self> {
        match seconds.checked_add(nanos.div_euclid(NANOS_PER_SECOND)) {
            Some(seconds) => Some(Self {
                seconds,
                nanos: nanos.rem_euclid(NANOS_PER_SECOND),
            }),
            None => None,
        }
    }

    pub const fn checked_add(self, other: Self) -> Option<Self> {
        match self.seconds.checked_add(other.seconds) {
            Some(seconds) => Self::normalized(seconds, self.nanos + other.nanos),
            None => None,
        }
    }

    pub const fn checked_sub(self, other: Self) -> Option<Self> {
        match self.seconds.checked_sub(other.seconds) {
            Some(seconds) => Self::normalized(seconds, self.nanos - other.nanos),
            None => None,
        }
    }

    /// The whole span in nanoseconds, if that fits.
    pub const fn to_nanos(self) -> Option<i64> {
        match self.seconds.checked_mul(NANOS_PER_SECOND) {
            Some(whole) => whole.checked_add(self.nanos),
            None => None,
        }
    }

    pub const fn from_nanos(nanos: i64) -> Self {
        Self {
            seconds: nanos.div_euclid(NANOS_PER_SECOND),
            nanos: nanos.rem_euclid(NANOS_PER_SECOND),
        }
    }
}

/// Two clocks' readings at one moment.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct SyncInstant {
    pub reference: u64,
    pub local: u64,
}

/// Why two clocks can't be related.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SyncError {
    /// Nothing has been learned yet.
    NoBase,
    /// One clock went back, or stood still, since the first reading.
    NotForward,
    /// The answer would be before either clock began, or won't fit.
    OutOfRange,
}

/// Working out a clock you can read cheaply against one that's right, as Zephyr's `timeutil_sync`: readings
/// of both are given to `update`, and skew is worked out across all of them, from the first to the latest.
/// Zephyr's skew is a float, and this one's in parts per billion, as a board may have no FPU.
#[derive(Clone, Copy, Debug)]
pub struct SyncState {
    reference_hz: u32,
    local_hz: u32,
    base: Option<SyncInstant>,
    latest: Option<SyncInstant>,
    /// Local time passes at `(1e9 + skew_ppb) / 1e9` of the rate it should, to reference.
    skew_ppb: i64,
}

const PPB: i128 = 1_000_000_000;

impl SyncState {
    pub const fn new(reference_hz: u32, local_hz: u32) -> Self {
        assert!(reference_hz > 0 && local_hz > 0, "a clock with no rate");
        Self {
            reference_hz,
            local_hz,
            base: None,
            latest: None,
            skew_ppb: 0,
        }
    }

    /// Records a pair of readings, the first of which becomes the base. Going backwards is refused.
    pub fn update(&mut self, instant: SyncInstant) -> Result<(), SyncError> {
        let Some(base) = self.base else {
            self.base = Some(instant);
            self.latest = Some(instant);
            return Ok(());
        };
        if instant.reference < base.reference || instant.local < base.local {
            return Err(SyncError::NotForward);
        }
        self.latest = Some(instant);
        Ok(())
    }

    /// What the latest readings say about the two rates, to be given to `set_skew`, if anything.
    pub fn estimate_skew_ppb(&self) -> Result<i64, SyncError> {
        let (base, latest) = (
            self.base.ok_or(SyncError::NoBase)?,
            self.latest.ok_or(SyncError::NoBase)?,
        );
        let reference = i128::from(latest.reference - base.reference);
        let local = i128::from(latest.local - base.local);
        if reference == 0 || local == 0 {
            return Err(SyncError::NotForward);
        }
        let expected_local = reference * i128::from(self.local_hz) / i128::from(self.reference_hz);
        if expected_local == 0 {
            return Err(SyncError::NotForward);
        }
        i64::try_from(local * PPB / expected_local - PPB).map_err(|_| SyncError::OutOfRange)
    }

    /// Takes a skew to correct by from now on. The range is more than a clock could be wrong by.
    pub fn set_skew_ppb(&mut self, skew_ppb: i64) -> Result<(), SyncError> {
        if skew_ppb <= -(PPB as i64) || skew_ppb >= PPB as i64 {
            return Err(SyncError::OutOfRange);
        }
        self.skew_ppb = skew_ppb;
        Ok(())
    }

    /// What the reference clock said, or will say, at this reading of the local one.
    pub fn reference_from_local(&self, local: u64) -> Result<u64, SyncError> {
        let base = self.base.ok_or(SyncError::NoBase)?;
        let elapsed = i128::from(local) - i128::from(base.local);
        let scale = i128::from(self.local_hz) * (PPB + i128::from(self.skew_ppb));
        // Down, not towards zero, so that a time before the base isn't a tick later than it should be.
        let reference = i128::from(base.reference) + (elapsed * i128::from(self.reference_hz) * PPB).div_euclid(scale);
        u64::try_from(reference).map_err(|_| SyncError::OutOfRange)
    }

    /// The reading of the local clock when the reference one says this.
    pub fn local_from_reference(&self, reference: u64) -> Result<u64, SyncError> {
        let base = self.base.ok_or(SyncError::NoBase)?;
        let elapsed = i128::from(reference) - i128::from(base.reference);
        let scale = i128::from(self.local_hz) * (PPB + i128::from(self.skew_ppb));
        let local = i128::from(base.local) + (elapsed * scale).div_euclid(i128::from(self.reference_hz) * PPB);
        u64::try_from(local).map_err(|_| SyncError::OutOfRange)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Rng;

    fn date(year: i64, month: u8, day: u8, hour: u8, minute: u8, second: u8) -> Civil {
        Civil {
            year,
            month,
            day,
            hour,
            minute,
            second,
        }
    }

    #[test]
    fn dates_known_from_elsewhere() {
        // Each is from `date -u -d`.
        for (when, seconds, weekday) in [
            (date(1970, 1, 1, 0, 0, 0), 0, 4),
            (date(2000, 2, 29, 12, 0, 0), 951_825_600, 2),
            (date(2038, 1, 19, 3, 14, 8), 2_147_483_648, 2),
            (date(1969, 12, 31, 23, 59, 59), -1, 3),
            (date(1900, 3, 1, 0, 0, 0), -2_203_891_200, 4),
            (date(2100, 3, 1, 0, 0, 0), 4_107_542_400, 1),
            (date(1, 1, 1, 0, 0, 0), -62_135_596_800, 1),
        ] {
            assert_eq!(timegm(&when), seconds, "{when:?}");
            assert_eq!(gmtime(seconds), when, "{seconds}");
            assert_eq!(when.weekday(), weekday, "{when:?}");
            assert!(when.is_valid());
        }
    }

    #[test]
    fn dates_that_dont_exist() {
        assert!(!date(2023, 2, 29, 0, 0, 0).is_valid());
        assert!(date(2024, 2, 29, 0, 0, 0).is_valid());
        assert!(!date(1900, 2, 29, 0, 0, 0).is_valid());
        assert!(date(2000, 2, 29, 0, 0, 0).is_valid());
        assert!(!date(2024, 4, 31, 0, 0, 0).is_valid());
        assert!(!date(2024, 13, 1, 0, 0, 0).is_valid());
        assert!(!date(2024, 0, 1, 0, 0, 0).is_valid());
        assert!(!date(2024, 1, 0, 0, 0, 0).is_valid());
        assert!(!date(2024, 1, 1, 24, 0, 0).is_valid());
        assert!(!date(2024, 1, 1, 0, 60, 0).is_valid());
        assert!(!date(2024, 1, 1, 0, 0, 60).is_valid());
    }

    #[test]
    fn any_second_there_and_back() {
        let mut rng = Rng::new(4);
        for _ in 0..50_000 {
            // About 300,000 years each way.
            let seconds = (rng.next() as i64) >> 20;
            let when = gmtime(seconds);
            assert!(when.is_valid(), "{when:?}");
            assert_eq!(timegm(&when), seconds);
        }
        // Days in order, across every leap rule.
        let mut days = 0;
        let mut previous = gmtime(-400 * 366 * SECONDS_PER_DAY);
        while days < 400 * 366 * 2 {
            days += 1;
            let next = gmtime((days - 400 * 366) * SECONDS_PER_DAY);
            let (before, after) = (
                days_from_civil(previous.year, previous.month, previous.day),
                days_from_civil(next.year, next.month, next.day),
            );
            assert_eq!(after - before, 1);
            assert!(next.weekday() == (previous.weekday() + 1) % 7);
            previous = next;
        }
    }

    #[test]
    fn timespecs_come_out_normal() {
        let ts = |seconds, nanos| Timespec { seconds, nanos };
        assert_eq!(Timespec::normalized(1, 1_500_000_000), Some(ts(2, 500_000_000)));
        assert_eq!(Timespec::normalized(1, -1), Some(ts(0, 999_999_999)));
        assert_eq!(Timespec::normalized(0, -1_000_000_000), Some(ts(-1, 0)));
        assert_eq!(Timespec::normalized(i64::MAX, NANOS_PER_SECOND), None);
        assert_eq!(
            ts(1, 900_000_000).checked_add(ts(1, 200_000_000)),
            Some(ts(3, 100_000_000))
        );
        assert_eq!(
            ts(1, 100_000_000).checked_sub(ts(1, 200_000_000)),
            Some(ts(-1, 900_000_000))
        );
        assert_eq!(ts(i64::MAX, 0).checked_add(ts(1, 0)), None);
        assert_eq!(ts(i64::MIN, 0).checked_sub(ts(1, 0)), None);
        assert_eq!(ts(-1, 900_000_000).to_nanos(), Some(-100_000_000));
        assert_eq!(Timespec::from_nanos(-100_000_000), ts(-1, 900_000_000));
        assert_eq!(ts(i64::MAX, 0).to_nanos(), None);
        assert!(ts(-1, 900_000_000) < ts(0, 0));
    }

    #[test]
    fn a_sync_needs_a_base_and_time_going_forward() {
        let mut sync = SyncState::new(1000, 1_000_000);
        assert_eq!(sync.estimate_skew_ppb(), Err(SyncError::NoBase));
        assert_eq!(sync.reference_from_local(0), Err(SyncError::NoBase));
        assert_eq!(sync.local_from_reference(0), Err(SyncError::NoBase));
        sync.update(SyncInstant {
            reference: 100,
            local: 200,
        })
        .unwrap();
        assert_eq!(sync.estimate_skew_ppb(), Err(SyncError::NotForward));
        assert_eq!(
            sync.update(SyncInstant {
                reference: 99,
                local: 201
            }),
            Err(SyncError::NotForward)
        );
        assert_eq!(
            sync.update(SyncInstant {
                reference: 101,
                local: 199
            }),
            Err(SyncError::NotForward)
        );
        assert_eq!(sync.set_skew_ppb(1_000_000_000), Err(SyncError::OutOfRange));
        assert_eq!(sync.set_skew_ppb(-1_000_000_000), Err(SyncError::OutOfRange));
    }

    #[test]
    fn a_clock_running_fast_is_corrected_for() {
        // Local is nominally 1 MHz against a 1 kHz reference, and runs 100 ppm fast.
        let mut sync = SyncState::new(1000, 1_000_000);
        sync.update(SyncInstant {
            reference: 5000,
            local: 7000,
        })
        .unwrap();
        // Before skew: at face value.
        assert_eq!(sync.reference_from_local(7000 + 2_000_000), Ok(7000));
        sync.update(SyncInstant {
            reference: 5000 + 100_000,
            local: 7000 + 100_010_000,
        })
        .unwrap();
        let skew = sync.estimate_skew_ppb().unwrap();
        assert_eq!(skew, 100_000);
        sync.set_skew_ppb(skew).unwrap();
        assert_eq!(sync.reference_from_local(7000 + 100_010_000), Ok(5000 + 100_000));
        assert_eq!(sync.local_from_reference(5000 + 100_000), Ok(7000 + 100_010_000));
        // Before the base is before the base, and before zero is nothing at all.
        assert_eq!(sync.reference_from_local(0), Ok(5000 - 7));
        assert_eq!(sync.local_from_reference(0), Err(SyncError::OutOfRange));
    }

    #[test]
    fn there_and_back_loses_less_than_a_tick_of_the_coarser_clock() {
        let mut rng = Rng::new(5);
        for _ in 0..5000 {
            let mut sync = SyncState::new(1 + rng.below(1 << 24) as u32, 1 + rng.below(1 << 24) as u32);
            let (reference, local) = (rng.below(1 << 40), rng.below(1 << 40));
            sync.update(SyncInstant { reference, local }).unwrap();
            sync.set_skew_ppb(rng.below(2_000_000) as i64 - 1_000_000).unwrap();
            let later = local + rng.below(1 << 40);
            let there = sync.reference_from_local(later).unwrap();
            let back = sync.local_from_reference(there).unwrap();
            let per_tick = (sync.local_hz / sync.reference_hz + 2) as u64;
            assert!(later.abs_diff(back) <= per_tick + 1, "{later} {back} {sync:?}");
        }
    }
}
