//! Resets of the things on a machine, as Zephyr's `reset` class has them: numbered lines that can be held in
//! reset or let go. The one that's here is the Zynq's, in its system registers, that have to be unlocked
//! to change, and locked again.

use crate::regs::Regs;

/// Why a reset request failed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ResetError {
    NoSuchLine,
    /// What was written didn't take.
    Device,
}

/// A reset controller. A device of this class has `&'static dyn ResetController` as its `api`.
pub trait ResetController: Sync {
    fn assert_line(&self, line: u32) -> Result<(), ResetError>;
    fn deassert_line(&self, line: u32) -> Result<(), ResetError>;
    /// Whether it's held in reset.
    fn status(&self, line: u32) -> Result<bool, ResetError>;
    /// A pulse: in reset, and straight back out.
    fn toggle(&self, line: u32) -> Result<(), ResetError> {
        self.assert_line(line)?;
        self.deassert_line(line)
    }
}

const SLCR_LOCK: usize = 0x004;
const SLCR_UNLOCK: usize = 0x008;
const LOCK_KEY: u32 = 0x767b;
const UNLOCK_KEY: u32 = 0xdf0d;
/// The FPGA's four, numbered as their bits in `FPGA_RST_CTRL`.
const FPGA_RST_CTRL: usize = 0x240;
const LINES: u32 = 4;

pub struct ZynqReset<R> {
    regs: R,
}

impl<R: Regs> ZynqReset<R> {
    pub const fn new(regs: R) -> Self {
        Self { regs }
    }

    pub fn regs(&mut self) -> &mut R {
        &mut self.regs
    }

    fn change(&mut self, line: u32, held: bool) -> Result<(), ResetError> {
        if line >= LINES {
            return Err(ResetError::NoSuchLine);
        }
        self.regs.write(SLCR_UNLOCK, UNLOCK_KEY);
        let now = self.regs.read(FPGA_RST_CTRL);
        let next = if held { now | 1 << line } else { now & !(1 << line) };
        self.regs.write(FPGA_RST_CTRL, next);
        let got = self.regs.read(FPGA_RST_CTRL);
        self.regs.write(SLCR_LOCK, LOCK_KEY);
        if got == next { Ok(()) } else { Err(ResetError::Device) }
    }

    pub fn assert_line(&mut self, line: u32) -> Result<(), ResetError> {
        self.change(line, true)
    }

    pub fn deassert_line(&mut self, line: u32) -> Result<(), ResetError> {
        self.change(line, false)
    }

    pub fn status(&mut self, line: u32) -> Result<bool, ResetError> {
        if line >= LINES {
            return Err(ResetError::NoSuchLine);
        }
        Ok(self.regs.read(FPGA_RST_CTRL) & 1 << line != 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Chip {
        locked: bool,
        control: u32,
    }

    impl Regs for Chip {
        fn read(&mut self, offset: usize) -> u32 {
            if offset == FPGA_RST_CTRL { self.control } else { 0 }
        }

        fn write(&mut self, offset: usize, value: u32) {
            match offset {
                SLCR_UNLOCK if value == UNLOCK_KEY => self.locked = false,
                SLCR_LOCK if value == LOCK_KEY => self.locked = true,
                FPGA_RST_CTRL if !self.locked => self.control = value,
                _ => {}
            }
        }
    }

    #[test]
    fn a_line_changes_alone_and_the_lock_goes_back() {
        let mut reset = ZynqReset::new(Chip {
            locked: true,
            control: 0b1000,
        });
        reset.assert_line(1).unwrap();
        assert_eq!(reset.regs.control, 0b1010);
        assert!(reset.regs.locked);
        assert_eq!(reset.status(1), Ok(true));
        reset.deassert_line(3).unwrap();
        assert_eq!(reset.regs.control, 0b0010);
        assert_eq!(reset.assert_line(4), Err(ResetError::NoSuchLine));
    }
}
