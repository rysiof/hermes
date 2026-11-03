//! Pulse width modulation, as Zephyr's class has it, in cycles of a clock. Below are the emulator, which
//! remembers, and the SiFive part. Capturing a waveform that comes in is in [`capture`].

pub mod capture;

use crate::regs::Regs;
pub use capture::{Capture, CaptureCallback, CaptureConfig, CaptureError, CaptureKind, CaptureMode, Capturer};

/// Why a PWM request failed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PwmError {
    InvalidChannel,
    /// More than the period can be, or a pulse longer than it.
    InvalidCycles,
    /// Something the hardware can't do.
    NotSupported,
    /// A capture's on, and has to be turned off first.
    Busy,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Polarity {
    /// High for the pulse, then low.
    Normal,
    /// Low for the pulse, then high.
    Inverted,
}

/// A PWM controller. A device of this class has `&'static dyn Pwm` as its `api`.
pub trait Pwm: Sync {
    fn cycles_per_second(&self, channel: u8) -> Result<u64, PwmError>;
    /// A period of zero turns it off, with a pulse of zero too. A pulse as long as the period means always
    /// on, and one of zero always off.
    fn set_cycles(&self, channel: u8, period: u32, pulse: u32, polarity: Polarity) -> Result<(), PwmError>;

    /// In nanoseconds, off whatever the clock is.
    fn set_nanoseconds(&self, channel: u8, period: u32, pulse: u32, polarity: Polarity) -> Result<(), PwmError> {
        let rate = self.cycles_per_second(channel)?;
        let to_cycles = |nanoseconds: u32| u64::from(nanoseconds) * rate / 1_000_000_000;
        let (period, pulse) = (to_cycles(period), to_cycles(pulse));
        let (Ok(period), Ok(pulse)) = (u32::try_from(period), u32::try_from(pulse)) else {
            return Err(PwmError::InvalidCycles);
        };
        self.set_cycles(channel, period, pulse, polarity)
    }

    /// Sets up a channel to measure what comes in, telling `callback` each time, with `user`. Refused with
    /// `Busy` while it's capturing, and by a controller that can't.
    fn configure_capture(
        &self,
        channel: u8,
        config: CaptureConfig,
        callback: CaptureCallback,
        user: usize,
    ) -> Result<(), PwmError> {
        let _ = (channel, config, callback, user);
        Err(PwmError::NotSupported)
    }

    /// Starts measuring, from the next edge.
    fn enable_capture(&self, channel: u8) -> Result<(), PwmError> {
        let _ = channel;
        Err(PwmError::NotSupported)
    }

    fn disable_capture(&self, channel: u8) -> Result<(), PwmError> {
        let _ = channel;
        Err(PwmError::NotSupported)
    }
}

/// What one channel was last told, for a test to look at.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct EmulChannel {
    pub period: u32,
    pub pulse: u32,
    pub polarity: Polarity,
}

pub struct Emul<const N: usize> {
    rate: u64,
    channels: [Option<EmulChannel>; N],
    captures: [Capturer; N],
    callbacks: [Option<(CaptureCallback, usize)>; N],
}

/// How far the emulator's capture counts, as many timers do.
pub const EMUL_CAPTURE_BITS: u32 = 32;

impl<const N: usize> Emul<N> {
    pub const fn new(rate: u64) -> Self {
        Self {
            rate,
            channels: [None; N],
            captures: [Capturer::new(EMUL_CAPTURE_BITS); N],
            callbacks: [None; N],
        }
    }

    pub fn configure_capture(
        &mut self,
        channel: u8,
        config: CaptureConfig,
        callback: CaptureCallback,
        user: usize,
    ) -> Result<(), PwmError> {
        let index = usize::from(channel);
        let capture = self.captures.get_mut(index).ok_or(PwmError::InvalidChannel)?;
        capture.configure(config)?;
        self.callbacks[index] = Some((callback, user));
        Ok(())
    }

    pub fn enable_capture(&mut self, channel: u8) -> Result<(), PwmError> {
        self.captures
            .get_mut(usize::from(channel))
            .ok_or(PwmError::InvalidChannel)?
            .enable()
    }

    pub fn disable_capture(&mut self, channel: u8) -> Result<(), PwmError> {
        self.captures
            .get_mut(usize::from(channel))
            .ok_or(PwmError::InvalidChannel)?
            .disable();
        Ok(())
    }

    /// The channel's input went to `level` at `time`, in cycles. Returns who to tell what, if that finished a
    /// measurement, for the caller to tell them once it's let go of this.
    #[allow(clippy::type_complexity)]
    pub fn edge(
        &mut self,
        channel: u8,
        time: u64,
        level: bool,
    ) -> Option<(CaptureCallback, usize, Result<Capture, CaptureError>)> {
        let index = usize::from(channel);
        let result = self.captures.get_mut(index)?.edge(time, level)?;
        let (callback, user) = self.callbacks[index]?;
        Some((callback, user, result))
    }

    pub const fn rate(&self) -> u64 {
        self.rate
    }

    pub fn set(&mut self, channel: u8, period: u32, pulse: u32, polarity: Polarity) -> Result<(), PwmError> {
        if pulse > period {
            return Err(PwmError::InvalidCycles);
        }
        *self
            .channels
            .get_mut(usize::from(channel))
            .ok_or(PwmError::InvalidChannel)? = Some(EmulChannel {
            period,
            pulse,
            polarity,
        });
        Ok(())
    }

    pub fn channel(&self, channel: u8) -> Option<EmulChannel> {
        *self.channels.get(usize::from(channel))?
    }

    /// Whether its output is high, this many cycles into a period.
    pub fn level_at(&self, channel: u8, cycle: u32) -> Option<bool> {
        let channel = self.channel(channel)?;
        if channel.period == 0 {
            return Some(channel.polarity == Polarity::Inverted);
        }
        let in_pulse = cycle % channel.period < channel.pulse;
        Some(in_pulse == (channel.polarity == Polarity::Normal))
    }
}

/// SiFive's PWM, as on the FU540 and Zephyr's `pwm_sifive`: one 31-bit counter, and four 16-bit
/// compares of what's left of it after scaling. The first compare is the period of all the others, as it
/// sets the counter back to zero. So what a channel's period can be is shared with the rest, and a
/// period needing a scale that loses a pulse's precision makes it less exact.
pub mod sifive {
    use super::{Polarity, PwmError, Regs};

    const CONFIG: usize = 0x00;
    const COUNT: usize = 0x08;
    const COMPARE0: usize = 0x20;

    const CONFIG_ZEROCMP: u32 = 1 << 9;
    const CONFIG_ENALWAYS: u32 = 1 << 12;
    const COMPARE_MAX: u32 = 0xffff;
    const SCALE_MAX: u32 = 15;
    /// The channels are compares 1 to 3, as 0 is the period.
    pub const CHANNELS: u8 = 3;

    pub struct SifivePwm<R> {
        regs: R,
        period: Option<u32>,
    }

    /// The smallest scale at which a period fits in a compare, so that it's as exact as it can be.
    pub fn scale_for(period: u32) -> Option<u32> {
        (0..=SCALE_MAX).find(|scale| (period - 1) >> scale <= COMPARE_MAX)
    }

    impl<R: Regs> SifivePwm<R> {
        pub const fn new(regs: R) -> Self {
            Self { regs, period: None }
        }

        pub fn regs(&mut self) -> &mut R {
            &mut self.regs
        }

        /// The output of a channel is high from its compare until the counter goes back to zero. So
        /// a normal pulse has the compare the width of the pulse before the end.
        pub fn set_cycles(&mut self, channel: u8, period: u32, pulse: u32, polarity: Polarity) -> Result<(), PwmError> {
            if channel >= CHANNELS {
                return Err(PwmError::InvalidChannel);
            }
            if pulse > period || (period == 0 && pulse != 0) {
                return Err(PwmError::InvalidCycles);
            }
            let compare = COMPARE0 + 4 * (usize::from(channel) + 1);
            if period == 0 {
                self.regs.write(compare, COMPARE_MAX);
                return Ok(());
            }
            let scale = scale_for(period).ok_or(PwmError::InvalidCycles)?;
            // All the channels have one period. If another's using a different one, this would change it.
            if self.period.is_some_and(|mine| mine != period) && self.other_channels_are_on(channel) {
                return Err(PwmError::NotSupported);
            }
            self.period = Some(period);
            self.regs.write(CONFIG, scale | CONFIG_ZEROCMP | CONFIG_ENALWAYS);
            self.regs.write(COMPARE0, (period - 1) >> scale);
            let high_from = match polarity {
                Polarity::Normal => period - pulse,
                Polarity::Inverted => pulse,
            };
            // Off the end of the count means never.
            let value = if high_from >= period {
                COMPARE_MAX
            } else {
                high_from >> scale
            };
            self.regs.write(compare, value);
            Ok(())
        }

        fn other_channels_are_on(&mut self, channel: u8) -> bool {
            (0..CHANNELS)
                .any(|other| other != channel && self.regs.read(COMPARE0 + 4 * (usize::from(other) + 1)) != COMPARE_MAX)
        }

        /// All outputs off, and nothing's using a period.
        pub fn init(&mut self) {
            self.regs.write(CONFIG, 0);
            self.regs.write(COUNT, 0);
            for channel in 0..=usize::from(CHANNELS) {
                self.regs.write(COMPARE0 + 4 * channel, COMPARE_MAX);
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        const CONFIG_SCALE_MASK: u32 = 0xf;

        struct Registers([u32; 16]);

        impl Regs for Registers {
            fn read(&mut self, offset: usize) -> u32 {
                self.0[offset / 4]
            }
            fn write(&mut self, offset: usize, value: u32) {
                self.0[offset / 4] = value;
            }
        }

        fn ready() -> SifivePwm<Registers> {
            let mut pwm = SifivePwm::new(Registers([0; 16]));
            pwm.init();
            pwm
        }

        fn compare(pwm: &mut SifivePwm<Registers>, index: usize) -> u32 {
            pwm.regs.read(COMPARE0 + 4 * index)
        }

        #[test]
        fn the_scale_is_the_least_that_fits() {
            assert_eq!(scale_for(1), Some(0));
            assert_eq!(scale_for(0x1_0000), Some(0));
            assert_eq!(scale_for(0x1_0001), Some(1));
            assert_eq!(scale_for(0x8000_0000), Some(15));
            assert_eq!(scale_for(u32::MAX), None);
        }

        #[test]
        fn a_period_and_pulse_go_where_they_should() {
            let mut pwm = ready();
            pwm.set_cycles(0, 1000, 250, Polarity::Normal).unwrap();
            assert_eq!(pwm.regs.read(CONFIG), CONFIG_ZEROCMP | CONFIG_ENALWAYS);
            assert_eq!(compare(&mut pwm, 0), 999);
            assert_eq!(compare(&mut pwm, 1), 750);
        }

        #[test]
        fn inverted_is_the_other_way_round() {
            let mut pwm = ready();
            pwm.set_cycles(1, 1000, 250, Polarity::Inverted).unwrap();
            assert_eq!(compare(&mut pwm, 2), 250);
        }

        #[test]
        fn a_long_period_takes_a_scale_and_everything_is_in_its_units() {
            let mut pwm = ready();
            pwm.set_cycles(0, 0x20_0000, 0x10_0000, Polarity::Normal).unwrap();
            assert_eq!(pwm.regs.read(CONFIG) & CONFIG_SCALE_MASK, 5);
            assert_eq!(compare(&mut pwm, 0), (0x20_0000 - 1) >> 5);
            assert_eq!(compare(&mut pwm, 1), 0x10_0000 >> 5);
        }

        #[test]
        fn all_on_and_all_off_are_the_two_ends() {
            let mut pwm = ready();
            pwm.set_cycles(0, 100, 100, Polarity::Normal).unwrap();
            assert_eq!(compare(&mut pwm, 1), 0);
            pwm.set_cycles(0, 100, 0, Polarity::Normal).unwrap();
            assert_eq!(compare(&mut pwm, 1), COMPARE_MAX);
        }

        #[test]
        fn channels_share_one_period_and_it_is_refused_to_change_it_under_another() {
            let mut pwm = ready();
            pwm.set_cycles(0, 1000, 10, Polarity::Normal).unwrap();
            pwm.set_cycles(1, 1000, 20, Polarity::Normal).unwrap();
            assert_eq!(
                pwm.set_cycles(1, 2000, 20, Polarity::Normal),
                Err(PwmError::NotSupported)
            );
            assert_eq!(compare(&mut pwm, 0), 999);
            // Turned off, it no longer minds.
            pwm.set_cycles(0, 0, 0, Polarity::Normal).unwrap();
            pwm.set_cycles(1, 2000, 20, Polarity::Normal).unwrap();
            assert_eq!(compare(&mut pwm, 0), 1999);
        }

        #[test]
        fn nonsense_is_refused() {
            let mut pwm = ready();
            assert_eq!(
                pwm.set_cycles(3, 100, 10, Polarity::Normal),
                Err(PwmError::InvalidChannel)
            );
            assert_eq!(
                pwm.set_cycles(0, 100, 101, Polarity::Normal),
                Err(PwmError::InvalidCycles)
            );
            assert_eq!(pwm.set_cycles(0, 0, 1, Polarity::Normal), Err(PwmError::InvalidCycles));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_emulator_says_what_its_output_would_be() {
        let mut pwm = Emul::<2>::new(1000);
        pwm.set(0, 10, 3, Polarity::Normal).unwrap();
        assert_eq!(pwm.level_at(0, 2), Some(true));
        assert_eq!(pwm.level_at(0, 3), Some(false));
        assert_eq!(pwm.level_at(0, 12), Some(true));
        pwm.set(1, 10, 3, Polarity::Inverted).unwrap();
        assert_eq!(pwm.level_at(1, 2), Some(false));
        assert_eq!(pwm.level_at(1, 3), Some(true));
        assert_eq!(pwm.set(0, 10, 11, Polarity::Normal), Err(PwmError::InvalidCycles));
        assert_eq!(pwm.set(2, 10, 1, Polarity::Normal), Err(PwmError::InvalidChannel));
        pwm.set(0, 0, 0, Polarity::Normal).unwrap();
        assert_eq!(pwm.level_at(0, 0), Some(false));
    }

    #[test]
    fn the_emulator_captures_what_it_is_fed_and_says_who_to_tell() {
        fn told(_: u8, _: Result<Capture, CaptureError>, _: usize) {}
        let mut pwm = Emul::<2>::new(1000);
        assert_eq!(pwm.enable_capture(1), Err(PwmError::NotSupported));
        let config = CaptureConfig::new(CaptureKind::Both, CaptureMode::Continuous);
        pwm.configure_capture(1, config, told, 7).unwrap();
        assert_eq!(pwm.configure_capture(2, config, told, 7), Err(PwmError::InvalidChannel));
        pwm.enable_capture(1).unwrap();
        assert_eq!(pwm.configure_capture(1, config, told, 7), Err(PwmError::Busy));
        let results: std::vec::Vec<_> = capture::edges_of(0, 400, 100, Polarity::Normal, 3)
            .filter_map(|(time, level)| pwm.edge(1, time, level))
            .map(|(_, user, result)| (user, result))
            .collect();
        let want = Ok(Capture {
            period: Some(400),
            pulse: Some(100),
        });
        assert_eq!(results, std::vec![(7, want), (7, want)]);
        assert!(pwm.edge(0, 0, true).is_none());
        pwm.disable_capture(1).unwrap();
        assert!(pwm.edge(1, 2000, true).is_none());
    }
}
