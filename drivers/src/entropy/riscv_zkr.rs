//! RISC-V's Zkr, as Zephyr's `entropy_riscv_zkr` (`ENTROPY_RISCV_ZKR`): the seed CSR, 0x015, which gives sixteen
//! bits at a time when its status says ES16, and has to be written as it's read, as a read alone traps. Machine
//! mode can always use it; a kernel in supervisor mode only once the machine-mode shim has set mseccfg.SSEED, as
//! it does whenever this driver is built. Zephyr's is a device with no node; here a node, `hermes,riscv-zkr`, says to
//! have it, as no ID register tells a hart without Zkr from one with.

use super::{Entropy, EntropyError};
use crate::bus::busy_wait_us;
use core::arch::asm;
use hermes_kcore::entropy::{fill_from, zkr_seed};

fn seed() -> u32 {
    let value: usize;
    // SAFETY: `csrrw` of seed with zero, which is how Zkr says to read it: the write is ignored, and nothing in
    // memory is touched. The devicetree says the hart has Zkr; one without it takes an illegal-instruction
    // exception here, which the kernel reports as fatal, as `tests/drivers/entropy:zkr_absent` sees.
    unsafe { asm!("csrrw {}, 0x015, zero", out(reg) value, options(nomem, nostack, preserves_flags)) };
    value as u32
}

pub struct RiscvZkr;

impl Entropy for RiscvZkr {
    fn fill(&self, buffer: &mut [u8]) -> Result<(), EntropyError> {
        fill_from(
            buffer,
            hermes_config::ENTROPY_RISCV_ZKR_MAX_RETRIES as u32,
            || zkr_seed(seed()),
            || busy_wait_us(hermes_config::ENTROPY_RISCV_ZKR_RETRY_WAIT_USEC as u32),
        )
    }
}

macro_rules! define_riscv_zkr {
    ($node:ident) => {
        pub mod $node {
            use super::*;

            static API: &'static dyn Entropy = &RiscvZkr;

            hermes_kcore::device_define!(
                pub DEVICE,
                node = hermes_dt::nodes::$node,
                level = PreKernel1,
                api = &API,
            );
        }
    };
}

hermes_dt::dt_foreach_okay_hermes_riscv_zkr!(define_riscv_zkr);
