//! The Intel 8042, the PC's keyboard controller, and its two PS/2 ports: Zephyr has no driver for it, only
//! for the controllers of the embedded controllers that took its place, so this is from the 8042's own
//! behaviour, under Zephyr's class. No hardware here: its two ports are a [`Regs`], the data port at offset 0
//! and the status and command port at 4.
//!
//! Starting it is the usual order: both ports held off and whatever's in its output buffer thrown away, its
//! configuration byte read and written back with interrupts and translation off, its self-test, which may put
//! the configuration back as it was and so has it written again, a look whether there's a second port at all,
//! and each port's own test. Translation off is what lets a keyboard's scan codes arrive as it sent them: with
//! it on the controller rewrites set 2 as set 1, as the first PCs' software expected.
//!
//! A byte in the output buffer is the first port's, or the second's if the status says so, and it's taken
//! from whichever by anyone who looks: an interrupt of either port, or a reader. So a byte goes to its port's
//! callback, or waits in a ring for its reader, wherever it was found. Whoever takes a callback's byte has the
//! [`Turn`] until there are no more: were an interrupt let take the next byte while the last was still on its
//! way to the callback, the callback would have them the wrong way round, or be in the middle of one when the
//! other came. Answers to the controller's own commands come through the same buffer, which is why those are
//! only asked with both ports held off.

use super::{Ps2Callback, Ps2Error};
use crate::regs::Regs;

/// The two I/O ports, as offsets.
pub mod reg {
    pub const DATA: usize = 0;
    pub const STATUS: usize = 4;
    pub const COMMAND: usize = 4;
}

const STATUS_OUTPUT_FULL: u32 = 1 << 0;
const STATUS_INPUT_FULL: u32 = 1 << 1;
/// The byte in the output buffer came from the second port.
const STATUS_SECOND: u32 = 1 << 5;
const STATUS_TIMEOUT: u32 = 1 << 6;
const STATUS_PARITY: u32 = 1 << 7;

mod command {
    pub const READ_CONFIG: u8 = 0x20;
    pub const WRITE_CONFIG: u8 = 0x60;
    pub const DISABLE_SECOND: u8 = 0xa7;
    pub const ENABLE_SECOND: u8 = 0xa8;
    pub const TEST_SECOND: u8 = 0xa9;
    pub const SELF_TEST: u8 = 0xaa;
    pub const TEST_FIRST: u8 = 0xab;
    pub const DISABLE_FIRST: u8 = 0xad;
    pub const WRITE_SECOND: u8 = 0xd4;
}

/// The configuration byte's bits.
pub mod config {
    pub const FIRST_INTERRUPT: u8 = 1 << 0;
    pub const SECOND_INTERRUPT: u8 = 1 << 1;
    /// A port's clock held low, so that what's on it can't send.
    pub const FIRST_HELD: u8 = 1 << 4;
    pub const SECOND_HELD: u8 = 1 << 5;
    /// Scan code set 2 rewritten as set 1 on its way through.
    pub const TRANSLATE: u8 = 1 << 6;
}

const SELF_TEST_PASSED: u8 = 0x55;
/// The most bytes thrown away at the start: more than the controller and both devices could have waiting.
const FLUSH_MOST: usize = 64;
/// How many bytes wait for a reader. A device's longest answer is a few.
pub const RING: usize = 16;

/// One of the controller's two ports: the keyboard's, by convention, and the mouse's.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Port {
    First = 0,
    Second = 1,
}

impl Port {
    const fn interrupt(self) -> u8 {
        match self {
            Port::First => config::FIRST_INTERRUPT,
            Port::Second => config::SECOND_INTERRUPT,
        }
    }

    const fn held(self) -> u8 {
        match self {
            Port::First => config::FIRST_HELD,
            Port::Second => config::SECOND_HELD,
        }
    }
}

/// What's kept of one port: who takes its bytes, and those nobody has yet.
#[derive(Clone, Copy)]
struct Channel {
    present: bool,
    callback: Option<(Ps2Callback, usize)>,
    bytes: [u8; RING],
    head: usize,
    count: usize,
    /// Bytes nobody had read by the time there was no more room, and bytes damaged on the wire.
    dropped: u32,
    damaged: u32,
}

impl Channel {
    const fn new() -> Self {
        Self {
            present: false,
            callback: None,
            bytes: [0; RING],
            head: 0,
            count: 0,
            dropped: 0,
            damaged: 0,
        }
    }

    /// Keeps a byte for a reader. The newest is what's lost if there's no room, so that what's kept is still
    /// what the device said, as far as it goes.
    fn push(&mut self, byte: u8) {
        if self.count == RING {
            self.dropped += 1;
            return;
        }
        self.bytes[(self.head + self.count) % RING] = byte;
        self.count += 1;
    }

    fn pop(&mut self) -> Option<u8> {
        if self.count == 0 {
            return None;
        }
        let byte = self.bytes[self.head];
        self.head = (self.head + 1) % RING;
        self.count -= 1;
        Some(byte)
    }
}

/// A byte for a callback, to be handed over once the controller's let go of.
pub type Delivery = (Ps2Callback, usize, u8);

/// Whether whoever's asking for bytes is the one handing them to callbacks, which only one can be at a time, and
/// which CPU it's on.
pub struct Turn {
    cpu: usize,
    mine: bool,
}

impl Turn {
    pub const fn new(cpu: usize) -> Self {
        Self { cpu, mine: false }
    }
}

/// Hands every byte there is to its callback, in the order they came and one at a time, on `cpu`, which has to
/// stay the one it's on, with nothing else running there, until this returns. `take` is
/// [`I8042::take`] with the controller held for only as long as that takes, so a callback can write to a port.
/// Called again meanwhile, by an interrupt or by a callback that reads, it does nothing: what's come since is
/// handed over by the one that was first.
pub fn deliver(cpu: usize, mut take: impl FnMut(&mut Turn) -> Option<Delivery>) {
    let mut turn = Turn::new(cpu);
    while let Some((callback, arg, byte)) = take(&mut turn) {
        callback(arg, byte);
    }
}

/// The controller. `wait`, wherever it's asked for, is called each time the controller isn't ready yet, and says
/// whether to go on waiting.
pub struct I8042<R: Regs> {
    regs: R,
    /// The configuration byte as last written, as reading it back would come through the output buffer among
    /// the devices' bytes.
    config: u8,
    channels: [Channel; 2],
    started: bool,
    /// The CPU of whoever has the [`Turn`]: a byte's on its way to its callback there.
    delivering: Option<usize>,
}

impl<R: Regs> I8042<R> {
    pub const fn new(regs: R) -> Self {
        Self {
            regs,
            config: config::FIRST_HELD | config::SECOND_HELD,
            channels: [Channel::new(); 2],
            started: false,
            delivering: None,
        }
    }

    fn until(&mut self, mask: u32, set: bool, wait: &mut dyn FnMut() -> bool) -> Result<(), Ps2Error> {
        while (self.regs.read(reg::STATUS) & mask != 0) != set {
            if !wait() {
                return Err(Ps2Error::Timeout);
            }
        }
        Ok(())
    }

    /// A command to the controller itself, once it's taken the last thing it was given.
    fn command(&mut self, command: u8, wait: &mut dyn FnMut() -> bool) -> Result<(), Ps2Error> {
        self.until(STATUS_INPUT_FULL, false, wait)?;
        self.regs.write(reg::COMMAND, u32::from(command));
        Ok(())
    }

    fn data(&mut self, value: u8, wait: &mut dyn FnMut() -> bool) -> Result<(), Ps2Error> {
        self.until(STATUS_INPUT_FULL, false, wait)?;
        self.regs.write(reg::DATA, u32::from(value));
        Ok(())
    }

    /// The controller's answer to a command, which is only asked with both ports held off.
    fn answer(&mut self, wait: &mut dyn FnMut() -> bool) -> Result<u8, Ps2Error> {
        self.until(STATUS_OUTPUT_FULL, true, wait)?;
        Ok(self.regs.read(reg::DATA) as u8)
    }

    fn write_config(&mut self, wait: &mut dyn FnMut() -> bool) -> Result<(), Ps2Error> {
        self.command(command::WRITE_CONFIG, wait)?;
        self.data(self.config, wait)
    }

    fn flush(&mut self) {
        for _ in 0..FLUSH_MOST {
            if self.regs.read(reg::STATUS) & STATUS_OUTPUT_FULL == 0 {
                break;
            }
            let _ = self.regs.read(reg::DATA);
        }
    }

    /// Resets the controller to what's wanted of it and finds which ports it has, leaving both held off until
    /// each is asked for.
    pub fn start(&mut self, wait: &mut dyn FnMut() -> bool) -> Result<(), Ps2Error> {
        self.started = false;
        self.delivering = None;
        self.channels = [Channel::new(); 2];
        self.command(command::DISABLE_FIRST, wait)?;
        self.command(command::DISABLE_SECOND, wait)?;
        self.flush();
        self.command(command::READ_CONFIG, wait)?;
        let found = self.answer(wait)?;
        self.config = (found | config::FIRST_HELD | config::SECOND_HELD)
            & !(config::FIRST_INTERRUPT | config::SECOND_INTERRUPT | config::TRANSLATE);
        self.write_config(wait)?;
        self.command(command::SELF_TEST, wait)?;
        if self.answer(wait)? != SELF_TEST_PASSED {
            return Err(Ps2Error::Device);
        }
        // Some put their configuration back as it was at power on when they test themselves, which lets both
        // devices send again: so it's written again, and whatever got through meanwhile thrown away.
        self.write_config(wait)?;
        self.flush();
        // A controller with one port ignores this, and its bit stays as it was.
        self.command(command::ENABLE_SECOND, wait)?;
        self.command(command::READ_CONFIG, wait)?;
        let second = self.answer(wait)? & config::SECOND_HELD == 0;
        self.command(command::DISABLE_SECOND, wait)?;
        self.command(command::TEST_FIRST, wait)?;
        self.channels[Port::First as usize].present = self.answer(wait)? == 0;
        if second {
            self.command(command::TEST_SECOND, wait)?;
            self.channels[Port::Second as usize].present = self.answer(wait)? == 0;
        }
        // The tests can leave it changed too.
        self.write_config(wait)?;
        self.flush();
        if !self.channels.iter().any(|channel| channel.present) {
            return Err(Ps2Error::NoDevice);
        }
        self.started = true;
        Ok(())
    }

    /// Whether the controller has this port, and it passed its test.
    pub fn has(&self, port: Port) -> bool {
        self.started && self.channels[port as usize].present
    }

    fn channel(&mut self, port: Port) -> Result<&mut Channel, Ps2Error> {
        if !self.has(port) {
            return Err(Ps2Error::NoDevice);
        }
        Ok(&mut self.channels[port as usize])
    }

    /// Lets a port's device send, with its bytes interrupting, or holds it off.
    pub fn allow(&mut self, port: Port, on: bool, wait: &mut dyn FnMut() -> bool) -> Result<(), Ps2Error> {
        self.channel(port)?;
        if on {
            self.config = self.config & !port.held() | port.interrupt();
        } else {
            self.config = self.config & !port.interrupt() | port.held();
        }
        self.write_config(wait)
    }

    /// Whether a port's device is let send.
    pub fn allowed(&self, port: Port) -> bool {
        self.has(port) && self.config & port.held() == 0
    }

    /// Who takes a port's bytes from now on, and lets its device send. What's waiting for a reader is a new
    /// callback's too, before anything that comes later, so that a code half of which had come is still whole.
    pub fn configure(
        &mut self,
        port: Port,
        callback: Option<(Ps2Callback, usize)>,
        wait: &mut dyn FnMut() -> bool,
    ) -> Result<(), Ps2Error> {
        self.channel(port)?.callback = callback;
        self.allow(port, true, wait)
    }

    /// Sends a byte to a port's device.
    pub fn write(&mut self, port: Port, value: u8, wait: &mut dyn FnMut() -> bool) -> Result<(), Ps2Error> {
        self.channel(port)?;
        if port == Port::Second {
            self.command(command::WRITE_SECOND, wait)?;
        }
        self.data(value, wait)?;
        // Until it's gone, so that nothing else written lands on it.
        self.until(STATUS_INPUT_FULL, false, wait)
    }

    /// Takes what's in the output buffer, a byte at a time, until one is for a callback, which is returned for
    /// the caller to hand over once it's let go of the controller, by [`deliver`]; the rest wait for their
    /// port's reader. `None` when there's nothing left, and the turn's given up, or it's somebody else's turn:
    /// that one looks again after each byte, so it finds whatever this caller came for.
    pub fn take(&mut self, turn: &mut Turn) -> Option<Delivery> {
        if !self.started || (self.delivering.is_some() && !turn.mine) {
            return None;
        }
        let delivery = self.next();
        turn.mine = delivery.is_some();
        self.delivering = turn.mine.then_some(turn.cpu);
        delivery
    }

    fn next(&mut self) -> Option<Delivery> {
        // What came before there was a callback to take it.
        for channel in &mut self.channels {
            if let Some((callback, arg)) = channel.callback
                && let Some(byte) = channel.pop()
            {
                return Some((callback, arg, byte));
            }
        }
        loop {
            let status = self.regs.read(reg::STATUS);
            if status & STATUS_OUTPUT_FULL == 0 {
                return None;
            }
            let byte = self.regs.read(reg::DATA) as u8;
            let port = if status & STATUS_SECOND != 0 {
                Port::Second
            } else {
                Port::First
            };
            let channel = &mut self.channels[port as usize];
            if status & (STATUS_TIMEOUT | STATUS_PARITY) != 0 {
                // Not what the device sent, or not sent at all.
                channel.damaged = channel.damaged.wrapping_add(1);
                continue;
            }
            match channel.callback {
                Some((callback, arg)) => return Some((callback, arg, byte)),
                None => channel.push(byte),
            }
        }
    }

    /// A byte that's waiting for this port's reader, who's on `cpu`. `Busy` if there's none and the reader's a
    /// callback, which on the CPU that's handing a byte over nobody else can be: no more's taken from the
    /// controller until it returns, so it'd wait for nothing.
    pub fn pop(&mut self, port: Port, cpu: usize) -> Result<Option<u8>, Ps2Error> {
        let byte = self.channel(port)?.pop();
        if byte.is_none() && self.delivering == Some(cpu) {
            return Err(Ps2Error::Busy);
        }
        Ok(byte)
    }

    /// Bytes from this port thrown away as damaged on the wire.
    pub fn damaged(&self, port: Port) -> u32 {
        self.channels[port as usize].damaged
    }

    /// Bytes lost for want of a reader.
    pub fn dropped(&self, port: Port) -> u32 {
        self.channels[port as usize].dropped
    }
}
