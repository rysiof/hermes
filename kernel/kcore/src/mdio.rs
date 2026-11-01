//! MDIO, as Zephyr's class has it: 16-bit registers of the PHYs on a management bus. The one that's here
//! is Cadence's GEM's, which is on many SoCs.

use crate::regs::Regs;

/// Why an MDIO request failed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MdioError {
    /// A PHY or register number past what a frame can say.
    InvalidAddress,
    /// The bus never finished what it was doing.
    Timeout,
    Busy,
}

/// An MDIO bus. A device of this class has `&'static dyn Mdio` as its `api`.
pub trait Mdio: Sync {
    fn read(&self, phy: u8, register: u8) -> Result<u16, MdioError>;
    fn write(&self, phy: u8, register: u8, value: u16) -> Result<(), MdioError>;
}

/// What a PHY's IEEE registers are, for what's on the other side.
pub const REGISTER_CONTROL: u8 = 0;
pub const REGISTER_STATUS: u8 = 1;
pub const REGISTER_ID_1: u8 = 2;
pub const REGISTER_ID_2: u8 = 3;
pub const REGISTER_ADVERTISE: u8 = 4;
/// No PHY answers this way, because nothing's holding the line down.
pub const ABSENT: u16 = 0xffff;

const NWCTRL: usize = 0x00;
const NWSTATUS: usize = 0x08;
const PHYMNTNC: usize = 0x34;
const NWCTRL_MANAGEMENT_ENABLE: u32 = 1 << 4;
const NWSTATUS_IDLE: u32 = 1 << 2;
const CLAUSE_22: u32 = 1 << 30;
const OP_WRITE: u32 = 1 << 28;
const OP_READ: u32 = 2 << 28;
const PHY_SHIFT: u32 = 23;
const REGISTER_SHIFT: u32 = 18;
/// Bits that have to be this, as the frame's turnaround.
const TURNAROUND: u32 = 2 << 16;
const MAX_ADDRESS: u8 = 31;
const POLLS: u32 = 100_000;

pub struct GemMdio<R> {
    regs: R,
}

impl<R: Regs> GemMdio<R> {
    pub const fn new(regs: R) -> Self {
        Self { regs }
    }

    pub fn regs(&mut self) -> &mut R {
        &mut self.regs
    }

    /// What it's used for needs this on, and otherwise leaves the MAC alone.
    pub fn init(&mut self) {
        let control = self.regs.read(NWCTRL);
        self.regs.write(NWCTRL, control | NWCTRL_MANAGEMENT_ENABLE);
    }

    fn wait(&mut self) -> Result<(), MdioError> {
        if (0..POLLS).any(|_| self.regs.read(NWSTATUS) & NWSTATUS_IDLE != 0) {
            Ok(())
        } else {
            Err(MdioError::Timeout)
        }
    }

    fn frame(phy: u8, register: u8, operation: u32, value: u16) -> Result<u32, MdioError> {
        if phy > MAX_ADDRESS || register > MAX_ADDRESS {
            return Err(MdioError::InvalidAddress);
        }
        Ok(CLAUSE_22
            | operation
            | u32::from(phy) << PHY_SHIFT
            | u32::from(register) << REGISTER_SHIFT
            | TURNAROUND
            | u32::from(value))
    }

    pub fn read(&mut self, phy: u8, register: u8) -> Result<u16, MdioError> {
        let frame = Self::frame(phy, register, OP_READ, 0)?;
        self.wait()?;
        self.regs.write(PHYMNTNC, frame);
        self.wait()?;
        Ok(self.regs.read(PHYMNTNC) as u16)
    }

    pub fn write(&mut self, phy: u8, register: u8, value: u16) -> Result<(), MdioError> {
        let frame = Self::frame(phy, register, OP_WRITE, value)?;
        self.wait()?;
        self.regs.write(PHYMNTNC, frame);
        self.wait()
    }
}

/// The PHY that's on a bus, as the lowest address that answers, and its two ID registers as one number.
pub fn find_phy(mdio: &dyn Mdio) -> Result<Option<(u8, u32)>, MdioError> {
    for phy in 0..=MAX_ADDRESS {
        let high = mdio.read(phy, REGISTER_ID_1)?;
        if high != ABSENT {
            return Ok(Some((
                phy,
                u32::from(high) << 16 | u32::from(mdio.read(phy, REGISTER_ID_2)?),
            )));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Chip {
        control: u32,
        frame: u32,
        busy_looks: u32,
        registers: [u16; 32],
    }

    impl Regs for Chip {
        fn read(&mut self, offset: usize) -> u32 {
            match offset {
                NWCTRL => self.control,
                PHYMNTNC => self.frame,
                NWSTATUS if self.busy_looks > 0 => {
                    self.busy_looks -= 1;
                    0
                }
                NWSTATUS => NWSTATUS_IDLE,
                _ => 0,
            }
        }

        fn write(&mut self, offset: usize, value: u32) {
            match offset {
                NWCTRL => self.control = value,
                PHYMNTNC if self.control & NWCTRL_MANAGEMENT_ENABLE != 0 => {
                    self.busy_looks = 3;
                    let register = (value >> REGISTER_SHIFT) as usize & 31;
                    self.frame = if value & OP_READ != 0 {
                        value & !0xffff | u32::from(self.registers[register])
                    } else {
                        self.registers[register] = value as u16;
                        value
                    };
                }
                _ => {}
            }
        }
    }

    fn bus() -> GemMdio<Chip> {
        let mut bus = GemMdio::new(Chip {
            control: 0,
            frame: 0,
            busy_looks: 0,
            registers: [0; 32],
        });
        bus.init();
        bus
    }

    #[test]
    fn frames_are_as_the_part_wants_and_wait_for_the_bus() {
        let mut bus = bus();
        bus.write(5, 4, 0x1234).unwrap();
        assert_eq!(
            bus.regs.frame,
            CLAUSE_22 | OP_WRITE | 5 << PHY_SHIFT | 4 << REGISTER_SHIFT | TURNAROUND | 0x1234
        );
        assert_eq!(bus.read(5, 4), Ok(0x1234));
    }

    #[test]
    fn addresses_a_frame_cannot_say_are_refused() {
        let mut bus = bus();
        assert_eq!(bus.read(32, 0), Err(MdioError::InvalidAddress));
        assert_eq!(bus.write(0, 32, 0), Err(MdioError::InvalidAddress));
    }

    #[test]
    fn a_bus_that_never_finishes_is_given_up_on() {
        let mut bus = bus();
        bus.regs.busy_looks = u32::MAX;
        assert_eq!(bus.read(0, 0), Err(MdioError::Timeout));
    }
}
