//! Blocks of registers that many drivers share, as Zephyr's `syscon`.

use crate::bus::{IrqCell, Mmio};
use hermes_kcore::regs::Regs;
use hermes_kcore::syscon::check;
pub use hermes_kcore::syscon::{Syscon, SysconError};

/// How to find one, by its class alone.
pub type SysconRef = &'static dyn Syscon;

pub struct Block {
    regs: IrqCell<Mmio>,
    size: usize,
}

impl Block {
    pub const fn new(base: usize, size: usize) -> Self {
        Self {
            regs: IrqCell::new(Mmio(base)),
            size,
        }
    }
}

impl Syscon for Block {
    fn size(&self) -> usize {
        self.size
    }

    fn read(&self, offset: usize) -> Result<u32, SysconError> {
        check(self.size, offset)?;
        Ok(self.regs.with(|regs| regs.read(offset)))
    }

    fn write(&self, offset: usize, value: u32) -> Result<(), SysconError> {
        check(self.size, offset)?;
        self.regs.with(|regs| regs.write(offset, value));
        Ok(())
    }

    fn update(&self, offset: usize, mask: u32, value: u32) -> Result<(), SysconError> {
        check(self.size, offset)?;
        self.regs.with(|regs| {
            let now = regs.read(offset);
            regs.write(offset, now & !mask | value & mask);
        });
        Ok(())
    }
}

macro_rules! define_syscon {
    ($node:ident) => {
        pub mod $node {
            use super::*;
            use hermes_dt::nodes::$node as node;

            pub static SYSCON: Block = Block::new(node::REG_ADDR, node::REG_SIZE);
            static API: SysconRef = &SYSCON;

            hermes_kcore::device_define!(pub DEVICE, node = hermes_dt::nodes::$node, level = PreKernel1, api = &API);
        }
    };
}

hermes_dt::dt_foreach_okay_syscon!(define_syscon);
