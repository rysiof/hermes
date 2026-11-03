//! A satellite navigation receiver on a serial line, after Zephyr's `gnss` class: NMEA 0183 or u-blox UBX or
//! both, a fix and the satellites in view told to functions registered for them, and the fix rate set and read
//! by UBX's CFG-RATE. All of the protocol is `hermes_kcore::gnss`, which is tested on the host.
//!
//! ```ignore
//! let mut gnss = Gnss::new();
//! gnss.receiver().on_data(on_fix)?;
//! gnss.set_fix_rate(200, &mut |frame| uart_write(frame), Timeout::from_millis(1000))?;
//! loop { gnss.pump(Timeout::Forever)?; }
//! ```
//!
//! The bytes come from the console's input, which is interrupt driven: until there's a class for other
//! serial ports, that's the only way in that every board has. What's sent to the receiver goes to whatever
//! the caller says, as the console's output is the log. Callbacks run on the thread that pumps, never in an
//! interrupt.

use crate::console::input;
use crate::sync::WaitError;
use crate::time::{self, Timeout};
pub use hermes_kcore::gnss::{
    Event, FixQuality, FixStatus, GnssData, Info, NavData, NoRoom, Receiver, Satellite, System, Utc, nmea, ubx,
};

/// Why something asked of the receiver didn't happen.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum GnssError {
    /// No answer in time.
    TimedOut,
    /// The receiver answered with ACK-NAK.
    Refused,
    /// A value it can't be asked for, such as a period of zero.
    Invalid,
}

impl From<WaitError> for GnssError {
    fn from(_: WaitError) -> Self {
        Self::TimedOut
    }
}

/// A receiver, with what it's made of what's come so far.
pub struct Gnss {
    receiver: Receiver,
}

impl Gnss {
    pub const fn new() -> Self {
        Self {
            receiver: Receiver::new(),
        }
    }

    /// For registering callbacks, and for what it's seen.
    pub fn receiver(&mut self) -> &mut Receiver {
        &mut self.receiver
    }

    /// Waits up to `timeout` for the next byte, and takes it.
    pub fn pump(&mut self, timeout: Timeout) -> Result<Option<Event>, GnssError> {
        let byte = input::read(timeout)?;
        Ok(self.receiver.push(byte))
    }

    /// Takes everything until `wanted` says yes to something, which it returns. `timeout` is for each byte,
    /// and `total_ms` for all of it.
    pub fn wait_for(
        &mut self,
        mut wanted: impl FnMut(&Event) -> bool,
        timeout: Timeout,
        total_ms: u64,
    ) -> Result<Event, GnssError> {
        let deadline = time::uptime_millis().saturating_add(total_ms);
        loop {
            if let Some(event) = self.pump(timeout)?
                && wanted(&event)
            {
                return Ok(event);
            }
            if time::uptime_millis() > deadline {
                return Err(GnssError::TimedOut);
            }
        }
    }

    /// Asks for a fix every `period_ms`, by CFG-RATE, and waits for the receiver to acknowledge it.
    pub fn set_fix_rate(
        &mut self,
        period_ms: u16,
        write: &mut dyn FnMut(&[u8]),
        timeout: Timeout,
        total_ms: u64,
    ) -> Result<(), GnssError> {
        if period_ms == 0 {
            return Err(GnssError::Invalid);
        }
        let mut frame = [0; 16];
        let rate = ubx::Rate {
            measurement_ms: period_ms,
            cycles: 1,
            time_reference: 0,
        };
        let length = ubx::cfg_rate(rate, &mut frame).ok_or(GnssError::Invalid)?;
        write(&frame[..length]);
        let answer = self.wait_for(
            |event| {
                matches!(
                    event,
                    Event::Ack(ubx::CLASS_CFG, ubx::CFG_RATE) | Event::Nak(ubx::CLASS_CFG, ubx::CFG_RATE)
                )
            },
            timeout,
            total_ms,
        )?;
        match answer {
            Event::Ack(..) => Ok(()),
            _ => Err(GnssError::Refused),
        }
    }

    /// How often it makes a fix, in milliseconds, by polling CFG-RATE.
    pub fn fix_rate(
        &mut self,
        write: &mut dyn FnMut(&[u8]),
        timeout: Timeout,
        total_ms: u64,
    ) -> Result<u32, GnssError> {
        let mut frame = [0; ubx::OVERHEAD];
        let length = ubx::poll(ubx::CLASS_CFG, ubx::CFG_RATE, &mut frame).ok_or(GnssError::Invalid)?;
        write(&frame[..length]);
        match self.wait_for(
            |event| matches!(event, Event::Rate(_) | Event::Nak(ubx::CLASS_CFG, ubx::CFG_RATE)),
            timeout,
            total_ms,
        )? {
            Event::Rate(rate) => Ok(u32::from(rate.measurement_ms) * u32::from(rate.cycles.max(1))),
            _ => Err(GnssError::Refused),
        }
    }
}

impl Default for Gnss {
    fn default() -> Self {
        Self::new()
    }
}
