//! Arm's FEAT_RNG, as Zephyr's `entropy_arm64` (`ENTROPY_ARM64_RNG`): RNDRRS, a 64-bit number reseeded from the
//! hardware's own source each time, or NZCV's Z set if it had none to give. Zephyr's is a device with no node,
//! as the source is an instruction; here a node, `hermes,arm64-rng`, says to have it. A CPU without FEAT_RNG,
//! which ID_AA64ISAR0_EL1 says, leaves the device not ready, as RNDRRS there would be undefined.

use super::{Entropy, EntropyError};
use crate::bus::busy_wait_us;
use core::arch::asm;
use hermes_kcore::entropy::{Draw, fill_from};

/// ID_AA64ISAR0_EL1's RNDR field, bits 60 to 63: nonzero when RNDR and RNDRRS are there.
const ISAR0_RNDR_SHIFT: u32 = 60;

fn has_rng() -> bool {
    let isar0: u64;
    // SAFETY: reads an ID register, which every Armv8-A CPU has at EL1, and touches nothing else.
    unsafe { asm!("mrs {}, ID_AA64ISAR0_EL1", out(reg) isar0, options(nomem, nostack, preserves_flags)) };
    isar0 >> ISAR0_RNDR_SHIFT != 0
}

fn rndrrs() -> Draw<8> {
    let value: u64;
    let ok: u64;
    // SAFETY: RNDRRS, by its encoding as LLVM may not know the name, only reached on a CPU with FEAT_RNG, which
    // `init` checks: it writes the register and NZCV, and nothing in memory.
    unsafe {
        asm!(
            "mrs {value}, s3_3_c2_c4_1",
            "cset {ok}, ne",
            value = out(reg) value,
            ok = out(reg) ok,
            options(nomem, nostack),
        )
    };
    if ok != 0 {
        Draw::Value(value.to_le_bytes())
    } else {
        Draw::NotYet
    }
}

pub struct Arm64Rng;

impl Entropy for Arm64Rng {
    fn fill(&self, buffer: &mut [u8]) -> Result<(), EntropyError> {
        // Asked again, for whoever didn't look at whether the device is ready.
        if !has_rng() {
            return Err(EntropyError::Failed);
        }
        fill_from(
            buffer,
            hermes_config::ENTROPY_ARM64_RNG_MAX_RETRIES as u32,
            rndrrs,
            || busy_wait_us(hermes_config::ENTROPY_ARM64_RNG_RETRY_WAIT_USEC as u32),
        )
    }
}

macro_rules! define_arm64_rng {
    ($node:ident) => {
        pub mod $node {
            use super::*;
            use hermes_kcore::device::Device;

            static API: &'static dyn Entropy = &Arm64Rng;

            fn init(_device: &'static Device) -> Result<(), i32> {
                const ENODEV: i32 = 19;
                if has_rng() { Ok(()) } else { Err(-ENODEV) }
            }

            hermes_kcore::device_define!(
                pub DEVICE,
                node = hermes_dt::nodes::$node,
                level = PreKernel1,
                init = init,
                api = &API,
            );
        }
    };
}

hermes_dt::dt_foreach_okay_hermes_arm64_rng!(define_arm64_rng);
