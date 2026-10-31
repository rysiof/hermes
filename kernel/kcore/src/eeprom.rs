//! EEPROMs, and the AT24 family of them over any I2C bus, from Atmel's datasheets and in the manner
//! of Zephyr's `eeprom_at2x`:
//!
//! - A write can't go past the end of a page, so writes are split at pages.
//! - While it's writing, a chip doesn't answer its address, and asking is how to know it's finished.
//! - Parts of up to 2 KiB have one address byte, and take the rest of an address in their bus address,
//!   so that a request can need a transfer per block.

use crate::i2c::{I2cBus, I2cError, I2cMsg};

/// Why an EEPROM request failed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum EepromError {
    /// Past the end of the chip.
    OutOfRange,
    /// It's marked read-only in the devicetree.
    ReadOnly,
    /// It never answered after a write, for as long as its write cycle is meant to take.
    Timeout,
    /// The bus it's on didn't work.
    Bus(I2cError),
}

impl From<I2cError> for EepromError {
    fn from(error: I2cError) -> Self {
        EepromError::Bus(error)
    }
}

/// An EEPROM, as in Zephyr's `eeprom_driver_api`. Requests from different threads don't mix.
pub trait Eeprom {
    /// How many bytes it holds.
    fn size(&self) -> usize;
    fn read(&self, offset: usize, buffer: &mut [u8]) -> Result<(), EepromError>;
    fn write(&self, offset: usize, data: &[u8]) -> Result<(), EepromError>;
}

/// How an AT24 is set up, by its devicetree node.
#[derive(Clone, Copy, Debug)]
pub struct At24Config {
    pub address: u8,
    pub size: usize,
    pub page_size: usize,
    /// In bits, so 8 or 16.
    pub address_width: u8,
    pub read_only: bool,
    /// How many times to ask a chip that's writing if it's finished. See `polls_for`.
    pub polls: u32,
}

/// How many polls make up a write cycle's timeout. Each is at least a START, an address and a STOP,
/// so about 11 clocks at 100 kHz: nine polls a millisecond. A faster bus only times out sooner in
/// polls' terms, which is still several times the 5 ms that real chips take.
pub const fn polls_for(timeout_ms: u32) -> u32 {
    timeout_ms * 9 + 1
}

/// An AT24 on the end of a bus.
pub struct At24<B> {
    bus: B,
    config: At24Config,
}

impl<B: I2cBus> At24<B> {
    pub const fn new(bus: B, config: At24Config) -> Self {
        Self { bus, config }
    }

    pub fn size(&self) -> usize {
        self.config.size
    }

    fn check(&self, offset: usize, length: usize) -> Result<(), EepromError> {
        match offset.checked_add(length) {
            Some(end) if end <= self.config.size => Ok(()),
            _ => Err(EepromError::OutOfRange),
        }
    }

    /// Where a byte is on the bus: which device address, and how many address bytes, and what they
    /// are. Also how far the same device address reaches, as a transfer mustn't go beyond that.
    fn locate(&self, offset: usize) -> (u8, [u8; 2], usize, usize) {
        let bytes = self.config.address_width as usize / 8;
        if bytes == 1 {
            let block = offset >> 8;
            let address = self.config.address + block as u8;
            (address, [offset as u8, 0], 1, 256 - (offset & 0xff))
        } else {
            (
                self.config.address,
                [(offset >> 8) as u8, offset as u8],
                2,
                self.config.size - offset,
            )
        }
    }

    pub fn read(&self, offset: usize, buffer: &mut [u8]) -> Result<(), EepromError> {
        self.check(offset, buffer.len())?;
        let mut at = offset;
        let mut rest = buffer;
        while !rest.is_empty() {
            let (address, bytes, count, reach) = self.locate(at);
            let (chunk, after) = rest.split_at_mut(reach.min(rest.len()));
            self.retry_while_writing(
                address,
                &mut [I2cMsg::Write(&bytes[..count]), I2cMsg::Read(&mut *chunk)],
            )?;
            at += chunk.len();
            rest = after;
        }
        Ok(())
    }

    /// A chip busy with its write cycle doesn't answer, which only means it has to be asked again.
    /// That's only known to be why when it's the address it didn't acknowledge.
    fn retry_while_writing(&self, address: u8, messages: &mut [I2cMsg]) -> Result<(), EepromError> {
        let mut polls = 0;
        loop {
            match self.bus.transfer(address, messages) {
                Err(I2cError::AddressNack) if polls < self.config.polls => polls += 1,
                Err(I2cError::AddressNack) => return Err(EepromError::Timeout),
                Err(other) => return Err(other.into()),
                Ok(()) => return Ok(()),
            }
        }
    }

    pub fn write(&self, offset: usize, data: &[u8]) -> Result<(), EepromError> {
        self.check(offset, data.len())?;
        if self.config.read_only {
            return Err(EepromError::ReadOnly);
        }
        let mut at = offset;
        let mut rest = data;
        while !rest.is_empty() {
            let (address, bytes, count, _) = self.locate(at);
            let room = self.config.page_size - at % self.config.page_size;
            let (chunk, after) = rest.split_at(room.min(rest.len()));
            self.retry_while_writing(address, &mut [I2cMsg::Write(&bytes[..count]), I2cMsg::Write(chunk)])?;
            // Waiting here rather than on the next attempt, so that when this returns the data's safe.
            self.retry_while_writing(address, &mut [I2cMsg::Write(&[])])?;
            at += chunk.len();
            rest = after;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i2c::bitbang::BitBang;
    use crate::i2c::sim::{At24Params, At24Target, WireBus};
    use crate::testutil::Rng;
    use core::cell::RefCell;
    use std::vec;
    use std::vec::Vec;

    struct SharedBus<M>(RefCell<BitBang<WireBus<At24Target<M>>>>);

    impl<M: AsRef<[u8]> + AsMut<[u8]>> I2cBus for SharedBus<M> {
        fn transfer(&self, address: u8, messages: &mut [I2cMsg]) -> Result<(), I2cError> {
            self.0.borrow_mut().transfer(address, messages)
        }
    }

    fn bus<const N: usize>(page_size: usize, address_bytes: u8, polls: u32) -> SharedBus<[u8; N]> {
        SharedBus(RefCell::new(BitBang::new(WireBus::new(At24Target::new(
            [0xff; N],
            At24Params {
                address: 0x50,
                page_size,
                address_bytes,
                write_cycle_polls: polls,
            },
        )))))
    }

    fn config(size: usize, page_size: usize, address_width: u8) -> At24Config {
        At24Config {
            address: 0x50,
            size,
            page_size,
            address_width,
            read_only: false,
            polls: 100,
        }
    }

    fn check_random<const N: usize>(seed: u64, page_size: usize, address_bytes: u8, polls: u32) {
        let shared = bus::<N>(page_size, address_bytes, polls);
        let chip = At24::new(&shared, config(N, page_size, address_bytes * 8));
        let mut rng = Rng::new(seed);
        let mut model = vec![0xffu8; N];
        for _ in 0..300 {
            let at = rng.below(N as u64) as usize;
            let length = (rng.below(page_size as u64 * 3) as usize + 1).min(N - at);
            if rng.below(3) == 0 {
                let mut back = vec![0; length];
                chip.read(at, &mut back).unwrap();
                assert_eq!(back, model[at..at + length], "at {at} length {length}");
            } else {
                let data: Vec<u8> = (0..length).map(|_| rng.next() as u8).collect();
                chip.write(at, &data).unwrap();
                model[at..at + length].copy_from_slice(&data);
            }
            let mut wires = shared.0.borrow_mut();
            let wires = wires.lines();
            assert_eq!(wires.violations(), 0);
            assert_eq!(wires.target().wraps(), 0, "a write ran over a page");
            assert_eq!(wires.target().memory(), &model[..]);
        }
    }

    #[test]
    fn random_requests_match_a_plain_memory_on_a_24c02() {
        check_random::<256>(0x24c02, 8, 1, 0);
    }

    #[test]
    fn random_requests_match_a_plain_memory_on_a_chip_that_takes_its_time() {
        check_random::<256>(0x24c03, 8, 1, 7);
    }

    #[test]
    fn random_requests_match_a_plain_memory_on_a_24c16() {
        check_random::<2048>(0x24c16, 16, 1, 3);
    }

    #[test]
    fn random_requests_match_a_plain_memory_on_a_24c256() {
        check_random::<32768>(0x24c256, 64, 2, 3);
    }

    #[test]
    fn past_the_end_never_reaches_the_bus() {
        let shared = bus::<256>(8, 1, 0);
        let chip = At24::new(&shared, config(256, 8, 8));
        assert_eq!(chip.read(256, &mut [0]), Err(EepromError::OutOfRange));
        assert_eq!(chip.read(255, &mut [0, 0]), Err(EepromError::OutOfRange));
        assert_eq!(chip.write(usize::MAX, &[0, 0]), Err(EepromError::OutOfRange));
        assert_eq!(shared.0.borrow_mut().lines().starts(), 0);
        chip.read(256, &mut []).unwrap();
        chip.write(256, &[]).unwrap();
    }

    #[test]
    fn a_read_only_chip_is_never_written() {
        let shared = bus::<256>(8, 1, 0);
        let chip = At24::new(
            &shared,
            At24Config {
                read_only: true,
                ..config(256, 8, 8)
            },
        );
        assert_eq!(chip.write(0, &[1]), Err(EepromError::ReadOnly));
        assert_eq!(shared.0.borrow_mut().lines().starts(), 0);
    }

    #[test]
    fn a_chip_that_never_answers_times_out() {
        let shared = bus::<256>(8, 1, u32::MAX);
        let chip = At24::new(&shared, config(256, 8, 8));
        assert_eq!(chip.write(0, &[1]), Err(EepromError::Timeout));
    }

    #[test]
    fn when_a_write_returns_the_chip_has_finished() {
        let shared = bus::<256>(8, 1, 5);
        let chip = At24::new(&shared, config(256, 8, 8));
        chip.write(0, &[1, 2, 3]).unwrap();
        // Answering means it isn't in a write cycle, unlike straight after a write without the wait.
        shared.0.borrow_mut().transfer(0x50, &mut [I2cMsg::Write(&[])]).unwrap();
    }

    #[test]
    fn a_failure_of_the_bus_comes_through_as_itself() {
        let shared = bus::<256>(8, 1, 0);
        shared.0.borrow_mut().lines().hold_sda_low(true);
        let chip = At24::new(&shared, config(256, 8, 8));
        assert_eq!(chip.write(0, &[1]), Err(EepromError::Bus(I2cError::BusStuck)));
    }
}
