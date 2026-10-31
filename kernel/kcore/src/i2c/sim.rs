//! What's on the far side of a simulated bus: the wires themselves, watched by a state machine as a
//! real target's would be, and an AT24 EEPROM from its datasheet, on the end of them. `hermes,sim-i2c`
//! is this. So is what the bit-banging is tested against on the host.
//!
//! The same hand wrote this and what's tested against it, so passing against it shows the code above
//! keeps to what its author believes the specification says, which is less than a real chip agreeing.
//! `tests/drivers/i2c` has real models for that, on the boards that can have them.

use super::bitbang::I2cLines;

/// One device on the bus, as the wires' state machine sees it.
pub trait I2cTarget {
    /// Is this address mine? `address` is 7 bits. Only asked once per START.
    fn matches(&self, address: u8) -> bool;
    /// It was addressed, and it says if it acknowledges.
    fn start(&mut self, address: u8, read: bool) -> bool;
    /// A byte from the controller, and whether it's acknowledged.
    fn write(&mut self, byte: u8) -> bool;
    /// The next byte for the controller.
    fn read(&mut self) -> u8;
    /// The controller acknowledged the byte, or told it to stop.
    fn read_done(&mut self, acknowledged: bool);
    /// A STOP or a repeated START has ended what it was doing. `stopped` says which.
    fn end(&mut self, stopped: bool);
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum WireState {
    Idle,
    /// Taking in a byte from the controller, with how many bits so far.
    Taking {
        bits: u8,
        is_address: bool,
    },
    /// The target's answer is on the line, for the ninth clock.
    Answering {
        ack: bool,
        then_read: bool,
        rose: bool,
    },
    /// Putting a byte out, with how many of its bits have gone.
    Giving {
        bits: u8,
        rose: bool,
    },
    /// The controller's answer is expected on the ninth clock.
    Answered {
        rose: bool,
        acked: bool,
    },
}

/// The two wires, and the state machine a target has on the end of them. Sampling happens as the
/// clock rises, and the target only moves data while it's low, as the specification has it.
pub struct WireBus<T> {
    target: T,
    scl_out: bool,
    sda_out: bool,
    sda_target: bool,
    state: WireState,
    shift: u8,
    selected: bool,
    reading: bool,
    starts: u32,
    stops: u32,
    violations: u32,
    stuck_low: bool,
    scl_stretch: u32,
    stretch_waited: u32,
    other_controller_at: Option<u32>,
    clock_rises: u32,
    other_controller_pulling: bool,
}

impl<T: I2cTarget> WireBus<T> {
    pub const fn new(target: T) -> Self {
        Self {
            target,
            scl_out: true,
            sda_out: true,
            sda_target: true,
            state: WireState::Idle,
            shift: 0,
            selected: false,
            reading: false,
            starts: 0,
            stops: 0,
            violations: 0,
            stuck_low: false,
            scl_stretch: 0,
            stretch_waited: 0,
            other_controller_at: None,
            clock_rises: 0,
            other_controller_pulling: false,
        }
    }

    pub fn target(&mut self) -> &mut T {
        &mut self.target
    }

    pub fn starts(&self) -> u32 {
        self.starts
    }

    pub fn stops(&self) -> u32 {
        self.stops
    }

    /// How many times the controller did something the specification doesn't allow: a START or STOP
    /// in the middle of a byte.
    pub fn violations(&self) -> u32 {
        self.violations
    }

    /// Makes something hold data low until this is called again, as a broken device would.
    pub fn hold_sda_low(&mut self, stuck: bool) {
        self.stuck_low = stuck;
    }

    /// The next time the clock is let go, something holds it low for this many polls.
    pub fn stretch(&mut self, polls: u32) {
        self.scl_stretch = polls;
    }

    pub fn stretches_waited(&self) -> u32 {
        self.stretch_waited
    }

    /// Another controller, sending a zero from this many clocks into the next START on.
    pub fn pull_sda_after_scl_rises(&mut self, clocks: u32) {
        self.other_controller_at = Some(clocks);
        self.clock_rises = 0;
        self.other_controller_pulling = false;
    }

    /// Leaves the target as if its controller went away while it was sending a zero bit.
    pub fn hold_mid_read(&mut self) {
        self.state = WireState::Giving { bits: 0, rose: false };
        self.shift = 0;
        self.sda_target = false;
        self.selected = true;
        self.reading = true;
    }

    fn line_sda(&self) -> bool {
        self.sda_out && self.sda_target && !self.stuck_low && !self.other_controller_pulling
    }

    /// A START or a STOP can only come where a byte could begin. The clock has to rise before either,
    /// which looks like a first bit, but after that it's in the middle of something.
    fn check_not_mid_byte(&mut self) {
        let mid_byte = matches!(
            self.state,
            WireState::Taking { bits: 2..=8, .. } | WireState::Giving { bits: 1..=7, .. }
        );
        if mid_byte {
            self.violations += 1;
        }
    }

    fn on_start(&mut self) {
        self.check_not_mid_byte();
        if self.selected {
            self.target.end(false);
        }
        self.selected = false;
        self.starts += 1;
        self.shift = 0;
        self.sda_target = true;
        self.state = WireState::Taking {
            bits: 0,
            is_address: true,
        };
    }

    fn on_stop(&mut self) {
        self.check_not_mid_byte();
        if self.selected {
            self.target.end(true);
        }
        self.selected = false;
        self.stops += 1;
        self.sda_target = true;
        self.state = WireState::Idle;
    }

    fn clock_rose(&mut self) {
        self.clock_rises += 1;
        if self.other_controller_at == Some(self.clock_rises) {
            self.other_controller_pulling = true;
            self.other_controller_at = None;
        }
        self.state = match self.state {
            WireState::Taking { bits, is_address } if bits < 8 => {
                self.shift = self.shift << 1 | u8::from(self.sda_out);
                WireState::Taking {
                    bits: bits + 1,
                    is_address,
                }
            }
            WireState::Answering { ack, then_read, .. } => WireState::Answering {
                ack,
                then_read,
                rose: true,
            },
            WireState::Giving { bits, .. } => WireState::Giving { bits, rose: true },
            WireState::Answered { .. } => WireState::Answered {
                rose: true,
                acked: !self.sda_out,
            },
            other => other,
        };
    }

    fn give_next_bit(&mut self, bits: u8) {
        self.sda_target = self.shift >> (7 - bits) & 1 != 0;
    }

    fn clock_fell(&mut self) {
        match self.state {
            WireState::Taking { bits: 8, is_address } => {
                let byte = self.shift;
                let (ack, then_read) = if is_address {
                    let address = byte >> 1;
                    let read = byte & 1 != 0;
                    let ack = self.target.matches(address) && self.target.start(address, read);
                    self.selected = ack;
                    self.reading = read;
                    (ack, read)
                } else {
                    (self.target.write(byte), false)
                };
                self.sda_target = !ack;
                self.state = WireState::Answering {
                    ack,
                    then_read,
                    rose: false,
                };
            }
            WireState::Answering {
                ack,
                then_read,
                rose: true,
            } => {
                self.sda_target = true;
                self.shift = 0;
                self.state = match (ack, then_read) {
                    (false, _) => WireState::Idle,
                    (true, false) => WireState::Taking {
                        bits: 0,
                        is_address: false,
                    },
                    (true, true) => {
                        self.shift = self.target.read();
                        self.give_next_bit(0);
                        WireState::Giving { bits: 0, rose: false }
                    }
                };
            }
            WireState::Giving { bits, rose: true } => {
                let bits = bits + 1;
                if bits == 8 {
                    self.sda_target = true;
                    self.state = WireState::Answered {
                        rose: false,
                        acked: false,
                    };
                } else {
                    self.give_next_bit(bits);
                    self.state = WireState::Giving { bits, rose: false };
                }
            }
            WireState::Answered { rose: true, acked } => {
                self.target.read_done(acked);
                if acked {
                    self.shift = self.target.read();
                    self.give_next_bit(0);
                    self.state = WireState::Giving { bits: 0, rose: false };
                } else {
                    self.state = WireState::Idle;
                }
            }
            _ => {}
        }
    }
}

impl<T: I2cTarget> I2cLines for WireBus<T> {
    fn set_scl(&mut self, high: bool) {
        let was = self.scl_out;
        self.scl_out = high;
        if high && !was {
            self.clock_rose();
        } else if !high && was {
            self.clock_fell();
        }
    }

    fn set_sda(&mut self, high: bool) {
        let was = self.sda_out;
        self.sda_out = high;
        if self.scl_out && was != high {
            if high {
                self.on_stop();
            } else {
                self.on_start();
            }
        }
    }

    fn read_scl(&mut self) -> bool {
        if !self.scl_out {
            return false;
        }
        if self.scl_stretch > 0 {
            if self.scl_stretch != u32::MAX {
                self.scl_stretch -= 1;
            }
            self.stretch_waited += 1;
            return false;
        }
        true
    }

    fn read_sda(&mut self) -> bool {
        self.line_sda()
    }

    fn delay(&mut self) {}
}

/// How an AT24 is set up, by its part number.
#[derive(Clone, Copy, Debug)]
pub struct At24Params {
    /// Its address on the bus. For parts that take some of the memory address there, the bottom of it.
    pub address: u8,
    pub page_size: usize,
    /// One for parts up to 24C16, whose biggest take the rest of the memory address in the device
    /// address. Two beyond that.
    pub address_bytes: u8,
    /// How many times it refuses to answer after a write, standing in for the 5 ms of a write cycle.
    pub write_cycle_polls: u32,
}

/// The most any part here has in a page.
const MAX_PAGE: usize = 256;

/// An AT24 EEPROM, from Atmel's AT24C datasheets:
///
/// - A byte address comes first in a write. Bytes after it land in the chip's page buffer, wrapping
///   around within the page, so a write that runs over a page overwrites its own start.
/// - Nothing reaches memory until a STOP. A repeated START instead throws it away.
/// - While it's writing, it doesn't acknowledge its address.
/// - A read comes from wherever its address counter is, rolling over at the end of the whole memory.
pub struct At24Target<M> {
    memory: M,
    params: At24Params,
    counter: usize,
    address_left: u8,
    block: usize,
    writing: bool,
    buffer: [u8; MAX_PAGE],
    buffered: [bool; MAX_PAGE],
    has_data: bool,
    busy_polls: u32,
    commits: u32,
    wraps: u32,
    /// The last byte went at the end of the page, so that another would go around to its start.
    page_full: bool,
}

impl<M: AsRef<[u8]> + AsMut<[u8]>> At24Target<M> {
    pub const fn new(memory: M, params: At24Params) -> Self {
        Self {
            memory,
            params,
            counter: 0,
            address_left: 0,
            block: 0,
            writing: false,
            buffer: [0; MAX_PAGE],
            buffered: [false; MAX_PAGE],
            has_data: false,
            busy_polls: 0,
            commits: 0,
            wraps: 0,
            page_full: false,
        }
    }

    pub fn memory(&self) -> &[u8] {
        self.memory.as_ref()
    }

    pub fn memory_mut(&mut self) -> &mut [u8] {
        self.memory.as_mut()
    }

    /// How many writes have reached memory.
    pub fn commits(&self) -> u32 {
        self.commits
    }

    /// How many times a write ran off the end of its page, which is never what anyone wants.
    pub fn wraps(&self) -> u32 {
        self.wraps
    }

    /// Bits of the device address that select memory, on parts with one address byte.
    fn block_bits(&self) -> u32 {
        if self.params.address_bytes != 1 {
            return 0;
        }
        (self.memory.as_ref().len().max(256) / 256).trailing_zeros()
    }

    fn commit(&mut self) {
        let page_size = self.params.page_size;
        let page_start = self.counter / page_size * page_size;
        for at in 0..page_size {
            if self.buffered[at] {
                self.memory.as_mut()[page_start + at] = self.buffer[at];
            }
        }
        self.commits += 1;
        self.busy_polls = self.params.write_cycle_polls;
        self.discard();
    }

    fn discard(&mut self) {
        self.has_data = false;
        self.buffered = [false; MAX_PAGE];
    }
}

impl<M: AsRef<[u8]> + AsMut<[u8]>> I2cTarget for At24Target<M> {
    fn matches(&self, address: u8) -> bool {
        address >> self.block_bits() == self.params.address >> self.block_bits()
    }

    fn start(&mut self, address: u8, read: bool) -> bool {
        if self.busy_polls > 0 {
            self.busy_polls -= 1;
            return false;
        }
        self.block = (address & ((1 << self.block_bits()) - 1)) as usize;
        self.writing = !read;
        self.address_left = if read { 0 } else { self.params.address_bytes };
        if self.block_bits() > 0 && read {
            // The block bits replace the top of the counter even for a read at the current address.
            let low = self.counter & 0xff;
            self.counter = self.block << 8 | low;
        }
        true
    }

    fn write(&mut self, byte: u8) -> bool {
        if self.address_left > 0 {
            let size = self.memory.as_ref().len();
            let high = if self.address_left == self.params.address_bytes {
                self.block << 8
            } else {
                self.counter << 8
            };
            self.counter = (high | byte as usize) % size;
            self.address_left -= 1;
            self.page_full = false;
            return true;
        }
        if self.page_full {
            self.wraps += 1;
            self.page_full = false;
        }
        let page_size = self.params.page_size;
        let at = self.counter % page_size;
        self.buffer[at] = byte;
        self.buffered[at] = true;
        self.has_data = true;
        if at == page_size - 1 {
            // Back to the start of the same page, not on to the next.
            self.page_full = true;
            self.counter = self.counter + 1 - page_size;
        } else {
            self.counter += 1;
        }
        true
    }

    fn read(&mut self) -> u8 {
        let memory = self.memory.as_ref();
        let byte = memory[self.counter % memory.len()];
        self.counter = (self.counter + 1) % memory.len();
        byte
    }

    fn read_done(&mut self, _acknowledged: bool) {}

    fn end(&mut self, stopped: bool) {
        if self.has_data {
            if stopped {
                // The counter never leaves the page in a write, so it says which one the buffer is for.
                self.commit();
            } else {
                self.discard();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::bitbang::BitBang;
    use super::super::{I2cError, I2cMsg};
    use super::*;

    fn chip(polls: u32) -> BitBang<WireBus<At24Target<[u8; 256]>>> {
        BitBang::new(WireBus::new(At24Target::new(
            [0xff; 256],
            At24Params {
                address: 0x50,
                page_size: 8,
                address_bytes: 1,
                write_cycle_polls: polls,
            },
        )))
    }

    #[test]
    fn a_write_past_the_page_lands_on_its_own_start() {
        let mut bus = chip(0);
        bus.transfer(0x50, &mut [I2cMsg::Write(&[6, 1, 2, 3, 4])]).unwrap();
        let memory = bus.lines().target().memory();
        assert_eq!(&memory[6..8], &[1, 2]);
        assert_eq!(&memory[0..2], &[3, 4]);
        assert_eq!(memory[8], 0xff, "never on to the next page");
        assert_eq!(bus.lines().target().wraps(), 1);
    }

    #[test]
    fn a_repeated_start_throws_a_write_away() {
        let mut bus = chip(0);
        let mut back = [0];
        bus.transfer(0x50, &mut [I2cMsg::Write(&[3, 0x77]), I2cMsg::Read(&mut back)])
            .unwrap();
        assert_eq!(bus.lines().target().memory()[3], 0xff);
        assert_eq!(bus.lines().target().commits(), 0);
    }

    #[test]
    fn a_chip_writing_does_not_answer() {
        let mut bus = chip(3);
        bus.transfer(0x50, &mut [I2cMsg::Write(&[0, 0x12])]).unwrap();
        for _ in 0..3 {
            assert_eq!(
                bus.transfer(0x50, &mut [I2cMsg::Write(&[])]),
                Err(I2cError::AddressNack)
            );
        }
        bus.transfer(0x50, &mut [I2cMsg::Write(&[])]).unwrap();
    }

    #[test]
    fn a_read_rolls_over_the_end_of_memory() {
        let mut bus = chip(0);
        bus.lines().target().memory_mut()[255] = 0xa5;
        bus.lines().target().memory_mut()[0] = 0x5a;
        let mut back = [0; 2];
        bus.transfer(0x50, &mut [I2cMsg::Write(&[255]), I2cMsg::Read(&mut back)])
            .unwrap();
        assert_eq!(back, [0xa5, 0x5a]);
    }

    #[test]
    fn small_parts_take_the_rest_of_the_address_in_the_device_address() {
        let mut bus = BitBang::new(WireBus::new(At24Target::new(
            [0xff; 2048],
            At24Params {
                address: 0x50,
                page_size: 16,
                address_bytes: 1,
                write_cycle_polls: 0,
            },
        )));
        bus.transfer(0x53, &mut [I2cMsg::Write(&[0x10, 0x42])]).unwrap();
        assert_eq!(bus.lines().target().memory()[0x310], 0x42);
        assert_eq!(
            bus.transfer(0x58, &mut [I2cMsg::Write(&[])]),
            Err(I2cError::AddressNack)
        );
    }
}
