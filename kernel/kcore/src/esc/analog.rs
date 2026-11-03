//! ESC protocols that are only a pulse's width: the throttle from none to full is a pulse from the
//! shortest to the longest, repeated at a rate the ESC can follow. The fast ones are servo PWM made
//! shorter, so that a pulse can come more often.
//!
//! | Protocol | Pulse at no throttle | At full |
//! |---|---|---|
//! | PWM | 1000 us | 2000 us |
//! | OneShot125 | 125 us | 250 us |
//! | OneShot42 | 41.7 us | 83.3 us |
//! | Multishot | 5 us | 25 us |
//!
//! A period has to leave the line low for a while after the longest pulse, or an ESC can't tell
//! where one ends: here at least a fiftieth of the longest pulse, which lets PWM go at the 490 Hz
//! that's usual for it, OneShot125 at up to 3.9 kHz and Multishot at up to 39 kHz.

/// Throttle in tenths of a percent, 0 to 1000.
pub const FULL: u16 = 1000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Protocol {
    Pwm,
    OneShot125,
    OneShot42,
    Multishot,
}

impl Protocol {
    /// The pulse at no throttle and at full, in nanoseconds.
    pub const fn range_ns(self) -> (u32, u32) {
        match self {
            Protocol::Pwm => (1_000_000, 2_000_000),
            Protocol::OneShot125 => (125_000, 250_000),
            Protocol::OneShot42 => (41_667, 83_333),
            Protocol::Multishot => (5_000, 25_000),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum AnalogError {
    /// A rate of zero, or faster than the protocol can go and still leave a gap after its longest pulse.
    Rate,
    /// More than full throttle.
    Throttle,
}

/// One protocol at one rate: what each throttle comes to.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Timing {
    protocol: Protocol,
    period_ns: u32,
}

impl Timing {
    pub const fn new(protocol: Protocol, rate_hz: u32) -> Result<Self, AnalogError> {
        if rate_hz == 0 {
            return Err(AnalogError::Rate);
        }
        let period_ns = 1_000_000_000 / rate_hz;
        let (_, longest) = protocol.range_ns();
        if period_ns < longest + longest / 50 {
            return Err(AnalogError::Rate);
        }
        Ok(Self { protocol, period_ns })
    }

    pub const fn protocol(&self) -> Protocol {
        self.protocol
    }

    pub const fn period_ns(&self) -> u32 {
        self.period_ns
    }

    /// The pulse for `throttle` tenths of a percent, rounded to the nearest nanosecond.
    pub const fn pulse_ns(&self, throttle: u16) -> Result<u32, AnalogError> {
        if throttle > FULL {
            return Err(AnalogError::Throttle);
        }
        let (low, high) = self.protocol.range_ns();
        let span = (high - low) as u64;
        Ok(low + ((span * throttle as u64 + FULL as u64 / 2) / FULL as u64) as u32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_protocol_goes_from_its_shortest_to_its_longest() {
        let oneshot = Timing::new(Protocol::OneShot125, 2000).unwrap();
        assert_eq!(oneshot.period_ns(), 500_000);
        assert_eq!(oneshot.pulse_ns(0), Ok(125_000));
        assert_eq!(oneshot.pulse_ns(500), Ok(187_500));
        assert_eq!(oneshot.pulse_ns(FULL), Ok(250_000));
        assert_eq!(oneshot.pulse_ns(FULL + 1), Err(AnalogError::Throttle));
        let pwm = Timing::new(Protocol::Pwm, 50).unwrap();
        assert_eq!(pwm.pulse_ns(250), Ok(1_250_000));
        let multishot = Timing::new(Protocol::Multishot, 32_000).unwrap();
        assert_eq!(multishot.pulse_ns(FULL), Ok(25_000));
        assert_eq!(
            Timing::new(Protocol::OneShot42, 11_000).unwrap().pulse_ns(0),
            Ok(41_667)
        );
    }

    #[test]
    fn a_rate_that_leaves_no_gap_is_refused() {
        assert_eq!(Timing::new(Protocol::Pwm, 0), Err(AnalogError::Rate));
        assert_eq!(Timing::new(Protocol::Pwm, 491), Err(AnalogError::Rate));
        assert!(Timing::new(Protocol::Pwm, 490).is_ok());
        assert_eq!(Timing::new(Protocol::OneShot125, 4000), Err(AnalogError::Rate));
        assert!(Timing::new(Protocol::OneShot125, 3900).is_ok());
        assert_eq!(Timing::new(Protocol::Multishot, 40_001), Err(AnalogError::Rate));
    }
}
