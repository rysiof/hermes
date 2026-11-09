//! A clock that's steered: PTP's time as a line through a local clock that's never touched, with an
//! offset that can be stepped and a rate that can be slewed, as a PTP hardware clock's registers would
//! be. What it's steered from is the kernel's: nanoseconds by the system timer's counter.

/// A clock PTP steers: its time at a local time, which is never stepped, set, stepped and slewed. A
/// [`SoftClock`] is one in software; a PTP hardware clock is another, whose own counter the local time is.
pub trait Clock {
    /// The time at a local time.
    fn at(&self, local: i64) -> i64;
    /// Makes it read `time` at `local`.
    fn set(&mut self, local: i64, time: i64);
    /// Steps it by `offset` nanoseconds, from `local` on.
    fn step(&mut self, local: i64, offset: i64);
    /// Its frequency, in parts per billion: positive is faster.
    fn rate_ppb(&self) -> f64;
    /// Changes its rate from `local` on, so that the time doesn't jump.
    fn set_rate_ppb(&mut self, local: i64, ppb: f64);
}

impl Clock for SoftClock {
    fn at(&self, local: i64) -> i64 {
        SoftClock::at(self, local)
    }

    fn set(&mut self, local: i64, time: i64) {
        SoftClock::set(self, local, time);
    }

    fn step(&mut self, local: i64, offset: i64) {
        SoftClock::step(self, local, offset);
    }

    fn rate_ppb(&self) -> f64 {
        SoftClock::rate_ppb(self)
    }

    fn set_rate_ppb(&mut self, local: i64, ppb: f64) {
        SoftClock::set_rate_ppb(self, local, ppb);
    }
}

/// Parts per trillion in one part per billion.
const PPT_PER_PPB: f64 = 1000.0;
const TRILLION: i128 = 1_000_000_000_000;

/// PTP time, in nanoseconds from its epoch, as a function of local nanoseconds.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct SoftClock {
    /// A local time, and what it was in PTP's time, from which everything after is counted.
    base_local: i64,
    base_time: i64,
    /// How much faster than the local clock, in parts per trillion.
    rate_ppt: i64,
}

impl SoftClock {
    /// At PTP's epoch when the local clock reads zero, running at its rate.
    pub const fn new() -> Self {
        Self {
            base_local: 0,
            base_time: 0,
            rate_ppt: 0,
        }
    }

    /// The time at a local time. Later local times never give earlier times, so long as nothing steps it.
    pub fn at(&self, local: i64) -> i64 {
        let elapsed = i128::from(local) - i128::from(self.base_local);
        let scaled = elapsed + (elapsed * i128::from(self.rate_ppt)).div_euclid(TRILLION);
        (i128::from(self.base_time) + scaled).clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64
    }

    /// Makes it read `time` at `local`, keeping its rate.
    pub fn set(&mut self, local: i64, time: i64) {
        self.base_local = local;
        self.base_time = time;
    }

    /// Steps it by `offset` nanoseconds, from now on.
    pub fn step(&mut self, local: i64, offset: i64) {
        let now = self.at(local);
        self.set(local, now.saturating_add(offset));
    }

    /// Its frequency against the local clock's, in parts per billion: positive is faster.
    pub fn rate_ppb(&self) -> f64 {
        self.rate_ppt as f64 / PPT_PER_PPB
    }

    /// Changes its rate from `local` on, so that the time doesn't jump.
    pub fn set_rate_ppb(&mut self, local: i64, ppb: f64) {
        let now = self.at(local);
        self.set(local, now);
        self.rate_ppt = (ppb * PPT_PER_PPB) as i64;
    }
}

impl Default for SoftClock {
    fn default() -> Self {
        Self::new()
    }
}
