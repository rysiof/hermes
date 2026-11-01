//! Battery-backed RAM. On a PC that's what's left of a CMOS clock's own 128 bytes after its registers. It's reached
//! through the same index and data ports as the clock, so each byte's two steps, with interrupts off.

pub use hermes_kcore::bbram::{Bbram, BbramError};

/// How to find it, by its class alone.
pub type BbramRef = &'static dyn Bbram;

#[cfg(CONFIG_BBRAM_MC146818)]
pub mod cmos {
    use super::*;
    use crate::shared::IrqCell;
    use crate::shared::port::{read8, write8};
    use hermes_kcore::bbram::check;

    const INDEX: u16 = 0x70;
    const DATA: u16 = 0x71;
    /// With the top bit of the index on, the NMI line stays masked. This is what firmware leaves it as.
    const REGISTER_D: u8 = 0x0d;
    const VALID_RAM: u8 = 1 << 7;

    pub struct Cmos {
        offset: u8,
        size: usize,
        /// So that the clock's interrupt can't move the index between here and the data.
        guard: IrqCell<()>,
    }

    impl Cmos {
        pub const fn new(offset: u8, size: usize) -> Self {
            Self {
                offset,
                size,
                guard: IrqCell::new(()),
            }
        }

        fn byte(&self, offset: usize) -> u8 {
            self.offset + offset as u8
        }
    }

    impl Bbram for Cmos {
        fn size(&self) -> usize {
            self.size
        }

        fn read(&self, offset: usize, out: &mut [u8]) -> Result<(), BbramError> {
            check(self.size, offset, out.len())?;
            for (index, byte) in out.iter_mut().enumerate() {
                *byte = self.guard.with(|_| {
                    write8(INDEX, self.byte(offset + index));
                    read8(DATA)
                });
            }
            Ok(())
        }

        fn write(&self, offset: usize, data: &[u8]) -> Result<(), BbramError> {
            check(self.size, offset, data.len())?;
            for (index, byte) in data.iter().enumerate() {
                self.guard.with(|_| {
                    write8(INDEX, self.byte(offset + index));
                    write8(DATA, *byte);
                });
            }
            Ok(())
        }

        fn check_invalid(&self) -> bool {
            self.guard.with(|_| {
                write8(INDEX, REGISTER_D);
                read8(DATA) & VALID_RAM == 0
            })
        }
    }

    macro_rules! define_cmos {
        ($node:ident) => {
            pub mod $node {
                use super::*;
                use hermes_dt::nodes::$node as node;

                pub static RAM: Cmos = Cmos::new(node::OFFSET as u8, node::SIZE as usize);
                static API: BbramRef = &RAM;

                hermes_kcore::device_define!(pub DEVICE, node = hermes_dt::nodes::$node, level = PreKernel1, api = &API);
            }
        };
    }

    hermes_dt::dt_foreach_okay_motorola_mc146818_bbram!(define_cmos);
}
