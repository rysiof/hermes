//! An RC receiver on a serial line: SBUS or CRSF frames, parsed as the bytes come, each stamped with the
//! time it was finished. The parsers are `hermes_kcore::rc`'s, and take a byte at a time from anywhere.
//!
//! There's no UART class yet for a second port, so [`Receiver::read_console`] takes them from the console's
//! input, which is interrupt driven. A board's console doesn't do 100000 baud 8E2 inverted, nor 420000:
//! that's the line, and QEMU has none. So what's shown is the stream, fed from the host.
//!
//! ```ignore
//! let mut receiver = hermes::rc::Receiver::crsf();
//! loop {
//!     match receiver.read_console(Timeout::from_millis(100)) {
//!         Ok(Event::Frame(frame)) => fly(&frame.channels),
//!         Ok(Event::LinkStatistics(statistics)) => note(statistics),
//!         Err(_) => failsafe(),
//!     }
//! }
//! ```

use crate::time;
pub use hermes_kcore::rc::{CHANNELS, Channels, crsf::LinkStatistics, ticks_to_us, us_to_ticks};
use hermes_kcore::rc::{crsf, sbus};

/// One frame of sticks and switches.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Frame {
    pub channels: Channels,
    /// The receiver says it's lost the transmitter: these are what it was set to hold.
    pub failsafe: bool,
    /// The receiver missed one, and this repeats the last.
    pub frame_lost: bool,
    /// Milliseconds since boot when it was finished.
    pub at_ms: u64,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Event {
    Frame(Frame),
    LinkStatistics(LinkStatistics),
}

/// How many good frames, and how much trouble, of each kind the protocol has.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Stats {
    Sbus(sbus::Stats),
    Crsf(crsf::Stats),
}

enum Parser {
    Sbus(sbus::Parser),
    Crsf(crsf::Parser),
}

pub struct Receiver {
    parser: Parser,
}

impl Receiver {
    pub const fn sbus() -> Self {
        Self {
            parser: Parser::Sbus(sbus::Parser::new()),
        }
    }

    pub const fn crsf() -> Self {
        Self {
            parser: Parser::Crsf(crsf::Parser::new()),
        }
    }

    pub fn stats(&self) -> Stats {
        match &self.parser {
            Parser::Sbus(parser) => Stats::Sbus(parser.stats()),
            Parser::Crsf(parser) => Stats::Crsf(parser.stats()),
        }
    }

    /// The line's been quiet for longer than a byte takes.
    pub fn line_idle(&mut self) {
        match &mut self.parser {
            Parser::Sbus(parser) => parser.line_idle(),
            Parser::Crsf(parser) => parser.line_idle(),
        }
    }

    /// One more byte from the line. Returns what it finished, if anything.
    pub fn push(&mut self, byte: u8) -> Option<Event> {
        match &mut self.parser {
            Parser::Sbus(parser) => parser.push(byte).map(|frame| {
                Event::Frame(Frame {
                    channels: frame.channels(),
                    failsafe: frame.failsafe,
                    frame_lost: frame.frame_lost,
                    at_ms: time::uptime_millis(),
                })
            }),
            Parser::Crsf(parser) => match parser.push(byte)? {
                crsf::Packet::RcChannels(ticks) => Some(Event::Frame(Frame {
                    channels: Channels::from_ticks(&ticks),
                    failsafe: false,
                    frame_lost: false,
                    at_ms: time::uptime_millis(),
                })),
                crsf::Packet::LinkStatistics(statistics) => Some(Event::LinkStatistics(statistics)),
                crsf::Packet::Other { .. } => None,
            },
        }
    }

    /// Reads the console's input until something's finished, or nothing's come for `timeout`, which is
    /// how long the line may be quiet, not how long this takes.
    #[cfg(CONFIG_CONSOLE_INPUT)]
    pub fn read_console(&mut self, timeout: time::Timeout) -> Result<Event, crate::sync::WaitError> {
        loop {
            let byte = crate::console::input::read(timeout)?;
            if let Some(event) = self.push(byte) {
                return Ok(event);
            }
        }
    }
}

/// What a receiver sends back to the transmitter, from a flight controller, as CRSF frames for the line.
pub use hermes_kcore::rc::crsf::{Frame as CrsfFrame, Telemetry};
