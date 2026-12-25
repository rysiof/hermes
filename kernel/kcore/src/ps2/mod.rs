//! PS/2, as Zephyr's `ps2` class has it: a port that a device's bytes come from one at a time, to a callback
//! from its interrupt or to whoever reads, and that bytes can be written to. Zephyr's controllers are those of
//! embedded controllers; the one here is the PC's own, the 8042, in [`i8042`], and what's on its two ports,
//! a keyboard and a mouse, are [`keyboard`] and [`mouse`], which make input events of what they say.

pub mod i8042;
pub mod keyboard;
pub mod mouse;

/// Why a request of a port failed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Ps2Error {
    /// Somebody else is in the middle of using the controller, and this caller can't wait: a callback that
    /// reads, when there's nothing there for it already.
    Busy,
    /// Nothing came, or the controller never took what it was given.
    Timeout,
    /// The controller hasn't got this port, or it failed its test.
    NoDevice,
    /// The controller or what's on the port answered with something other than it should have.
    Device,
    /// What's on the port can't do what's needed of it.
    Unsupported,
}

/// What's called with each byte from a port, from its interrupt: Zephyr's `ps2_callback_t`, with an
/// argument of the caller's where Zephyr's has the device. Interrupts are masked in it even when it's a
/// thread's read of the other port that found the byte, and it's never called again before it's returned. It
/// can write to a port. Reading from one gives it what was already waiting there for a reader, and then
/// [`Ps2Error::Busy`]: nothing more's taken from the controller until it's returned, so an answer to what it
/// wrote is for whoever reads later.
pub type Ps2Callback = fn(arg: usize, data: u8);

/// A PS/2 port. A device of this class has `&'static dyn Ps2` as its `api`.
pub trait Ps2: Sync {
    /// Zephyr's `ps2_config`: sets what's called with each byte, lets the device send, and has its bytes
    /// interrupt. With `None` they're kept, a few of them, for [`Ps2::read`]; what of those nobody's read goes
    /// to the next callback that's set, first.
    fn config(&self, callback: Option<(Ps2Callback, usize)>) -> Result<(), Ps2Error>;
    /// Zephyr's `ps2_write`: sends a byte to the device.
    fn write(&self, value: u8) -> Result<(), Ps2Error>;
    /// Zephyr's `ps2_read`: the next byte that no callback took, waiting a while for one, but not in a callback.
    fn read(&self) -> Result<u8, Ps2Error>;
    /// Zephyr's `ps2_enable_callback`: lets the device send again.
    fn enable_callback(&self) -> Result<(), Ps2Error>;
    /// Zephyr's `ps2_disable_callback`: holds the device off, its clock low, so that what it has to say waits.
    fn disable_callback(&self) -> Result<(), Ps2Error>;
    /// How many of the device's bytes came damaged and were thrown away, which Zephyr has no way to say: from
    /// a callback, that this has changed since its last byte is that there's a hole before this one.
    fn damaged(&self) -> u32;
}

/// A device's answer to a command byte it took.
pub const ACK: u8 = 0xfa;
/// Its answer to one it wants again.
pub const RESEND: u8 = 0xfe;
/// What it says when its self-test passed, after power on or a reset.
pub const SELF_TEST_PASSED: u8 = 0xaa;

/// Commands every device takes.
pub mod command {
    pub const RESET: u8 = 0xff;
    pub const ENABLE: u8 = 0xf4;
    pub const IDENTIFY: u8 = 0xf2;
}

/// How many times a byte's sent again when the device asks for it.
const RESENDS: usize = 3;
/// How many bytes that aren't an answer are passed over on the way to one: what a device was in the middle of
/// saying when it was interrupted.
const STRAYS: usize = 8;
/// How many times a read that timed out is tried again while a device tests itself, which takes one half a
/// second and more.
const SELF_TEST_READS: usize = 10;

/// Sends a command byte, or one of its arguments, and waits for the device to acknowledge it, sending it again
/// if that's what it asks.
pub fn send(port: &dyn Ps2, byte: u8) -> Result<(), Ps2Error> {
    for _ in 0..RESENDS {
        port.write(byte)?;
        let mut answer = port.read()?;
        for _ in 0..STRAYS {
            if answer == ACK || answer == RESEND {
                break;
            }
            answer = port.read()?;
        }
        match answer {
            ACK => return Ok(()),
            RESEND => continue,
            _ => return Err(Ps2Error::Device),
        }
    }
    Err(Ps2Error::Device)
}

/// Resets what's on the port, and waits for it to say its self-test passed.
pub fn reset(port: &dyn Ps2) -> Result<(), Ps2Error> {
    send(port, command::RESET)?;
    for _ in 0..SELF_TEST_READS {
        match port.read() {
            Ok(SELF_TEST_PASSED) => return Ok(()),
            Ok(_) => return Err(Ps2Error::Device),
            Err(Ps2Error::Timeout) => continue,
            Err(error) => return Err(error),
        }
    }
    Err(Ps2Error::Timeout)
}

#[cfg(test)]
mod model;
#[cfg(test)]
mod tests;
