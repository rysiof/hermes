//! Maxim's DS1307 real-time clock on I2C, `maxim,ds1307`, as Zephyr's `rtc_ds1307`: seven BCD registers from 0,
//! seconds to year, read and written in one go from a register pointer the write's first byte sets, so that the
//! chip's copy of the time can't move between them. Its year is two digits, taken as 2000 to 2099. A time is set
//! in two writes, the date first as the first of its month: see `set_time`.
//!
//! The seconds register's top bit, CH, stops the oscillator, as a chip whose battery died comes up: one that's
//! stopped holds no time worth reading, so `get_time` says `TimeUnset` until `set_time` writes a time, whose seconds
//! have CH clear and so start it. Zephyr's `init` starts it at once, which makes such a chip's 2000-01-01 read as a
//! time; here `init` leaves it to `set_time`. An hour can come in 12-hour form, with bit 6 set and bit 5 PM,
//! which is read as such; it's always written in 24-hour form.

use crate::calendar::{DateTime, RtcError, from_bcd, to_bcd};
use crate::i2c::I2cBus;

pub const SECONDS: u8 = 0x00;
pub const DATE: u8 = 0x04;
pub const CONTROL: u8 = 0x07;
/// The clock halt bit, in the seconds register.
pub const CH: u8 = 1 << 7;
const HOURS_12: u8 = 1 << 6;
const HOURS_PM: u8 = 1 << 5;

pub struct Ds1307<B> {
    bus: B,
    address: u8,
}

impl<B: I2cBus> Ds1307<B> {
    pub const fn new(bus: B, address: u8) -> Self {
        Self { bus, address }
    }

    /// The square wave off, as Zephyr's leaves it unless its node asks for one. A stopped oscillator is left
    /// stopped, for `set_time` to start with a time worth having.
    pub fn init(&self) -> Result<(), RtcError> {
        self.bus.write(self.address, &[CONTROL, 0]).map_err(|_| RtcError::Io)
    }

    fn registers(&self) -> Result<[u8; 7], RtcError> {
        let mut regs = [0; 7];
        self.bus
            .write_read(self.address, &[SECONDS], &mut regs)
            .map_err(|_| RtcError::Io)?;
        Ok(regs)
    }

    fn write_from_seconds(&self, regs: &[u8; 7]) -> Result<(), RtcError> {
        let mut out = [0; 8];
        out[0] = SECONDS;
        out[1..].copy_from_slice(regs);
        self.bus.write(self.address, &out).map_err(|_| RtcError::Io)
    }

    pub fn get_time(&self) -> Result<DateTime, RtcError> {
        let regs = self.registers()?;
        if regs[0] & CH != 0 {
            return Err(RtcError::TimeUnset);
        }
        let field = |value: u8| from_bcd(value).ok_or(RtcError::TimeUnset);
        let hour = if regs[2] & HOURS_12 != 0 {
            // 12 AM is midnight, and 12 PM noon.
            let hour = field(regs[2] & 0x1f)?;
            if !(1..=12).contains(&hour) {
                return Err(RtcError::TimeUnset);
            }
            hour % 12 + if regs[2] & HOURS_PM != 0 { 12 } else { 0 }
        } else {
            field(regs[2] & 0x3f)?
        };
        let time = DateTime::new(
            2000 + u16::from(field(regs[6])?),
            field(regs[5] & 0x1f)?,
            field(regs[4] & 0x3f)?,
            hour,
            field(regs[1] & 0x7f)?,
            field(regs[0] & 0x7f)?,
        );
        if !time.is_valid() {
            return Err(RtcError::TimeUnset);
        }
        Ok(time)
    }

    /// The time, with the weekday worked out from it, Sunday 1, as Zephyr's `tm_wday + 1` has it: the chip only
    /// counts it, and nothing here reads it back.
    pub fn set_time(&self, time: &DateTime) -> Result<(), RtcError> {
        if !time.is_valid() {
            return Err(RtcError::InvalidTime);
        }
        if !(2000..=2099).contains(&time.year) {
            return Err(RtcError::OutOfRange);
        }
        // Two writes, for QEMU's model, which keeps a calendar and normalises each register's date as it comes, so
        // that one write of the 31st from a February would make the 2nd of March: first the 1st of the new month and
        // year, then all of it. A real DS1307's registers are each their own, and the first write does it no harm.
        // If the second fails, it's tried again, and then what the chip held before is put back.
        let (month, year) = (to_bcd(time.month), to_bcd((time.year % 100) as u8));
        let before = self.registers()?;
        self.bus
            .write(self.address, &[DATE, 0x01, month, year])
            .map_err(|_| RtcError::Io)?;
        let time = [
            to_bcd(time.second),
            to_bcd(time.minute),
            to_bcd(time.hour),
            time.weekday() + 1,
            to_bcd(time.day),
            month,
            year,
        ];
        if self.write_from_seconds(&time).is_ok() || self.write_from_seconds(&time).is_ok() {
            return Ok(());
        }
        let _ = self.write_from_seconds(&before);
        Err(RtcError::Io)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i2c::{I2cError, I2cMsg};
    use core::cell::RefCell;

    /// QEMU's `ds1338`: a register pointer the first byte of a write sets, which reads and writes move on, and
    /// registers that hold what's written to them, CH and all.
    struct Chip {
        regs: RefCell<[u8; 64]>,
        pointer: RefCell<usize>,
        /// How many of the next writes of all seven time registers to refuse.
        fail_full_writes: RefCell<u8>,
    }

    const ADDRESS: u8 = 0x68;

    impl Chip {
        fn new(regs: [u8; 8]) -> Self {
            let mut all = [0; 64];
            all[..8].copy_from_slice(&regs);
            Self {
                regs: RefCell::new(all),
                pointer: RefCell::new(0),
                fail_full_writes: RefCell::new(0),
            }
        }
    }

    impl I2cBus for Chip {
        fn transfer(&self, address: u8, messages: &mut [I2cMsg]) -> Result<(), I2cError> {
            if address != ADDRESS {
                return Err(I2cError::AddressNack);
            }
            let mut pointer = self.pointer.borrow_mut();
            let mut regs = self.regs.borrow_mut();
            for message in messages {
                match message {
                    I2cMsg::Write(data) => {
                        let mut failing = self.fail_full_writes.borrow_mut();
                        if data.len() == 8 && *failing > 0 {
                            *failing -= 1;
                            return Err(I2cError::DataNack);
                        }
                        if let Some((first, rest)) = data.split_first() {
                            *pointer = usize::from(*first) & 63;
                            for byte in rest {
                                regs[*pointer] = *byte;
                                *pointer = (*pointer + 1) & 63;
                            }
                        }
                    }
                    I2cMsg::Read(buffer) => {
                        for byte in buffer.iter_mut() {
                            *byte = regs[*pointer];
                            *pointer = (*pointer + 1) & 63;
                        }
                    }
                }
            }
            Ok(())
        }
    }

    #[test]
    fn a_time_set_is_the_time_read() {
        let chip = Chip::new([0; 8]);
        let rtc = Ds1307::new(&chip, ADDRESS);
        let time = DateTime::new(2024, 2, 29, 23, 59, 58);
        rtc.set_time(&time).unwrap();
        assert_eq!(rtc.get_time().unwrap(), time);
        assert_eq!(chip.regs.borrow()[..7], [0x58, 0x59, 0x23, 5, 0x29, 0x02, 0x24]);
    }

    // As a chip whose battery died comes up: stopped, at 2000-01-01, which is a valid date but no time.
    #[test]
    fn a_stopped_oscillator_holds_no_time_until_one_is_set() {
        let chip = Chip::new([CH, 0, 0, 1, 0x01, 0x01, 0x00, 0x93]);
        let rtc = Ds1307::new(&chip, ADDRESS);
        rtc.init().unwrap();
        assert_eq!(chip.regs.borrow()[7], 0, "no square wave");
        assert_eq!(rtc.get_time(), Err(RtcError::TimeUnset), "init left it stopped");
        let time = DateTime::new(2020, 1, 1, 10, 34, 12);
        rtc.set_time(&time).unwrap();
        assert_eq!(chip.regs.borrow()[0] & CH, 0, "started by the time set");
        assert_eq!(rtc.get_time().unwrap(), time);
    }

    #[test]
    fn a_set_whose_second_write_fails_is_tried_again_then_undone() {
        let chip = Chip::new([0x30, 0x15, 0x08, 1, 0x10, 0x06, 0x24, 0]);
        let rtc = Ds1307::new(&chip, ADDRESS);
        let time = DateTime::new(2025, 3, 31, 1, 2, 3);
        *chip.fail_full_writes.borrow_mut() = 1;
        rtc.set_time(&time).unwrap();
        assert_eq!(rtc.get_time().unwrap(), time, "the second try took");
        let before = *chip.regs.borrow();
        *chip.fail_full_writes.borrow_mut() = 2;
        assert_eq!(rtc.set_time(&DateTime::new(2026, 2, 28, 0, 0, 0)), Err(RtcError::Io));
        assert_eq!(*chip.regs.borrow(), before, "put back as it was");
    }

    #[test]
    fn twelve_hour_form_reads_as_the_day_has_it() {
        for (hour, expected) in [
            (HOURS_12 | 0x12, 0),
            (HOURS_12 | HOURS_PM | 0x12, 12),
            (HOURS_12 | HOURS_PM | 0x11, 23),
        ] {
            let chip = Chip::new([0, 0, hour, 1, 0x01, 0x01, 0x24, 0]);
            assert_eq!(Ds1307::new(&chip, ADDRESS).get_time().unwrap().hour, expected);
        }
        let chip = Chip::new([0, 0, HOURS_12 | 0x13, 1, 0x01, 0x01, 0x24, 0]);
        assert_eq!(Ds1307::new(&chip, ADDRESS).get_time(), Err(RtcError::TimeUnset));
    }

    #[test]
    fn what_it_cant_hold_is_refused_and_nonsense_isnt_a_time() {
        let chip = Chip::new([0x59, 0x59, 0x23, 1, 0x31, 0x02, 0x24, 0]);
        let rtc = Ds1307::new(&chip, ADDRESS);
        assert_eq!(rtc.get_time(), Err(RtcError::TimeUnset), "February the 31st");
        assert_eq!(
            rtc.set_time(&DateTime::new(2100, 1, 1, 0, 0, 0)),
            Err(RtcError::OutOfRange)
        );
        assert_eq!(
            rtc.set_time(&DateTime::new(2024, 2, 30, 0, 0, 0)),
            Err(RtcError::InvalidTime)
        );
        assert_eq!(Ds1307::new(&chip, 0x69).get_time(), Err(RtcError::Io));
    }
}
