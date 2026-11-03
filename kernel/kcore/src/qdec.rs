//! Quadrature decoding: two lines, A and B, a quarter of a cycle apart, so that which one changes first
//! says which way an encoder is turning, and every change is a count. An index line, Z, pulses once a
//! revolution, at the same place each time.
//!
//! Zephyr's qdec drivers are sensors, giving `SENSOR_CHAN_ROTATION`, the angle within a revolution in
//! degrees, and some `SENSOR_CHAN_RPM`. Here it's a class of its own, [`Qdec`], with the same
//! quantities in a [`Sample`], in `SensorValue`'s millionths, so as not to add channels to the sensor
//! class under work going on there. It's two channels' difference.
//!
//! [`Decoder`] is what a decoder does with the lines, which hardware does by itself and an emulator
//! here does in software. Both lines changing at once can't be told apart from going either way, so
//! it's not counted, and is counted as an error: it means the lines changed faster than they were looked at.

use crate::sensor::SensorValue;

/// Why a decoder couldn't say.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum QdecError {
    /// Nothing's happened yet to say anything about.
    NoData,
    /// A setting that can't be, such as no counts to a revolution.
    Invalid,
}

/// What a fetch says.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Sample {
    /// Counts since it started, four to a line of the encoder, forwards positive.
    pub count: i64,
    /// Degrees into a revolution, from the index once there's been one, 0 to under 360.
    pub rotation: SensorValue,
    /// Revolutions a minute, since the fetch before, forwards positive.
    pub rpm: SensorValue,
    /// Whether the index has been seen, so that `rotation` is from it.
    pub indexed: bool,
    /// Changes of both lines at once, since it started.
    pub errors: u32,
}

/// A decoder. A device of this class has `&'static dyn Qdec` as its `api`.
pub trait Qdec: Sync {
    /// A sample of where it is, and how fast it's going.
    fn fetch(&self) -> Result<Sample, QdecError>;
}

/// What one change of the lines means: +1, -1, nothing, or not knowable.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Step {
    Forward,
    Backward,
    Still,
    Illegal,
}

/// From the lines before, as `a << 1 | b`, and after: forwards is A leading, 00, 10, 11, 01.
const fn step(before: u8, after: u8) -> Step {
    match (before, after) {
        (0b00, 0b10) | (0b10, 0b11) | (0b11, 0b01) | (0b01, 0b00) => Step::Forward,
        (0b10, 0b00) | (0b11, 0b10) | (0b01, 0b11) | (0b00, 0b01) => Step::Backward,
        (before, after) if before == after => Step::Still,
        _ => Step::Illegal,
    }
}

/// Keeps the count from the lines, and where the index was.
#[derive(Clone, Copy, Debug)]
pub struct Decoder {
    lines: Option<u8>,
    count: i64,
    errors: u32,
    counts_per_revolution: u32,
    /// The count at the last index, which `rotation` goes from.
    index_at: Option<i64>,
    /// For working out speed: the count and time at the last fetch.
    last_fetch: Option<(i64, u64)>,
}

impl Decoder {
    /// For an encoder of `counts_per_revolution`, which is four times its lines.
    pub const fn new(counts_per_revolution: u32) -> Self {
        Self {
            lines: None,
            count: 0,
            errors: 0,
            counts_per_revolution,
            index_at: None,
            last_fetch: None,
        }
    }

    /// The lines are now at these levels.
    pub fn lines(&mut self, a: bool, b: bool) -> Step {
        let now = u8::from(a) << 1 | u8::from(b);
        let Some(before) = self.lines.replace(now) else {
            // The first look only says where they are.
            return Step::Still;
        };
        let step = step(before, now);
        match step {
            Step::Forward => self.count += 1,
            Step::Backward => self.count -= 1,
            Step::Illegal => self.errors = self.errors.saturating_add(1),
            Step::Still => {}
        }
        step
    }

    /// The index line pulsed, so this is the place a revolution starts.
    pub fn index(&mut self) {
        self.index_at = Some(self.count);
    }

    pub const fn count(&self) -> i64 {
        self.count
    }

    /// A sample, `now_us` being the time in microseconds, for the speed since the last.
    pub fn sample(&mut self, now_us: u64) -> Result<Sample, QdecError> {
        if self.counts_per_revolution == 0 {
            return Err(QdecError::Invalid);
        }
        if self.lines.is_none() {
            return Err(QdecError::NoData);
        }
        let cpr = i64::from(self.counts_per_revolution);
        let from = self.count - self.index_at.unwrap_or(0);
        // Less than a revolution of counts, so this fits for any u32 of them.
        let rotation = SensorValue::micro(from.rem_euclid(cpr) * 360_000_000 / cpr);
        let rpm = match self.last_fetch {
            Some((count, then)) if now_us > then => {
                // Millionths of a revolution a minute: counts * 60 s * 10^6 us * 10^6 over counts a turn and
                // microseconds. In 64 bits, dividing first where a long gap's counts would overflow it.
                let counts = self.count - count;
                let per = cpr.saturating_mul(i64::try_from(now_us - then).unwrap_or(i64::MAX));
                let micro_rpm = match counts.checked_mul(60_000_000_000_000) {
                    Some(scaled) => scaled / per,
                    None => (counts.saturating_mul(60_000_000) / per).saturating_mul(1_000_000),
                };
                SensorValue::micro(micro_rpm)
            }
            _ => SensorValue::micro(0),
        };
        self.last_fetch = Some((self.count, now_us));
        Ok(Sample {
            count: self.count,
            rotation,
            rpm,
            indexed: self.index_at.is_some(),
            errors: self.errors,
        })
    }
}

/// The levels of A and B at each count of a turn, from 00, forwards: what an encoder makes, for an emulator.
pub const fn levels_at(count: i64) -> (bool, bool) {
    match count.rem_euclid(4) {
        0 => (false, false),
        1 => (true, false),
        2 => (true, true),
        _ => (false, true),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn turn(decoder: &mut Decoder, from: i64, counts: i64) {
        let direction = counts.signum();
        for at in 1..=counts.abs() {
            let (a, b) = levels_at(from + at * direction);
            decoder.lines(a, b);
        }
    }

    fn started(cpr: u32) -> Decoder {
        let mut decoder = Decoder::new(cpr);
        decoder.lines(false, false);
        decoder
    }

    #[test]
    fn every_change_is_a_count_and_the_order_says_which_way() {
        let mut decoder = started(400);
        turn(&mut decoder, 0, 10);
        assert_eq!(decoder.count(), 10);
        turn(&mut decoder, 10, -25);
        assert_eq!(decoder.count(), -15);
        assert_eq!(decoder.sample(0).unwrap().errors, 0);
    }

    #[test]
    fn the_table_has_four_ways_forward_four_back_and_four_impossible() {
        let mut counts = [0; 4];
        for before in 0..4 {
            for after in 0..4 {
                let index = match step(before, after) {
                    Step::Forward => 0,
                    Step::Backward => 1,
                    Step::Still => 2,
                    Step::Illegal => 3,
                };
                counts[index] += 1;
            }
        }
        assert_eq!(counts, [4, 4, 4, 4]);
    }

    #[test]
    fn both_lines_at_once_is_an_error_and_not_a_count() {
        let mut decoder = started(400);
        assert_eq!(decoder.lines(true, true), Step::Illegal);
        assert_eq!(decoder.count(), 0);
        assert_eq!(decoder.sample(0).unwrap().errors, 1);
        // And it goes on from where the lines are now.
        assert_eq!(decoder.lines(false, true), Step::Forward);
    }

    #[test]
    fn rotation_is_within_a_revolution_and_from_the_index() {
        let mut decoder = started(400);
        turn(&mut decoder, 0, 100);
        assert_eq!(decoder.sample(0).unwrap().rotation, SensorValue::whole(90));
        assert!(!decoder.sample(0).unwrap().indexed);
        decoder.index();
        turn(&mut decoder, 100, 450);
        let sample = decoder.sample(0).unwrap();
        assert!(sample.indexed);
        assert_eq!(sample.rotation, SensorValue::whole(45));
        turn(&mut decoder, 550, -100);
        assert_eq!(decoder.sample(0).unwrap().rotation, SensorValue::whole(315));
    }

    #[test]
    fn speed_is_counts_over_time_since_the_last_fetch() {
        let mut decoder = started(1000);
        decoder.sample(0).unwrap();
        // 500 counts of 1000 in 10 ms is half a revolution in a hundredth of a second: 3000 rpm.
        turn(&mut decoder, 0, 500);
        assert_eq!(decoder.sample(10_000).unwrap().rpm, SensorValue::whole(3000));
        turn(&mut decoder, 500, -250);
        assert_eq!(decoder.sample(20_000).unwrap().rpm, SensorValue::whole(-1500));
        // No time is no speed, rather than a division by zero.
        assert_eq!(decoder.sample(20_000).unwrap().rpm, SensorValue::micro(0));
    }

    #[test]
    fn nothing_seen_is_no_data_and_no_counts_is_invalid() {
        assert_eq!(Decoder::new(400).sample(0), Err(QdecError::NoData));
        assert_eq!(started(0).sample(0), Err(QdecError::Invalid));
    }
}
