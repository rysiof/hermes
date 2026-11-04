//! Non-secure state's half: calling one of the Secure image's veneers.

use crate::abi::{Call, VENEER_BYTES};
use core::arch::asm;

/// EXC_RETURN for going back to a Non-secure thread on PSP, with no FP context: as
/// `0xffff_fffd` is in Secure state, but with S and ES clear.
pub const EXC_RETURN_THREAD_PSP: usize = 0xffff_ffbc;

/// Calls `call` in the table of veneers at `table`, which is the `hermes,tz-secure-calls` node.
///
/// # Safety
///
/// `table` must be where the Secure image put its veneers, and only one thread may be inside the
/// Secure image at a time, as it has one stack for these calls: `hermes::tz` makes sure of that.
pub unsafe fn call(table: usize, call: Call, a0: u32, a1: u32, a2: u32) -> u64 {
    // The Thumb bit, as for any BLX: the SG at the target makes it a call into Secure state.
    let target = table + call as usize * VENEER_BYTES + 1;
    let (low, high): (u32, u32);
    // SAFETY: the veneer is an AAPCS function of three words answering two, which keeps r4-r11 as
    // AAPCS says and clears the caller-saved registers it doesn't answer in. The caller vouches
    // for the rest.
    unsafe {
        asm!(
            "blx {target}",
            target = in(reg) target,
            inout("r0") a0 => low,
            inout("r1") a1 => high,
            inout("r2") a2 => _,
            clobber_abi("C"),
        );
    }
    u64::from(high) << 32 | u64::from(low)
}
