//! The TT instruction: what the SAU, the IDAU and the MPU say about an address, as ACLE's
//! `cmse_TT` and `cmse_check_address_range` have it.

use core::arch::asm;

/// The response's fields.
pub const MREGION_VALID: u32 = 1 << 16;
pub const SREGION_VALID: u32 = 1 << 17;
pub const READ: u32 = 1 << 18;
pub const READ_WRITE: u32 = 1 << 19;
/// Readable, and Non-secure: only in Secure state.
pub const NONSECURE_READ: u32 = 1 << 20;
pub const NONSECURE_READ_WRITE: u32 = 1 << 21;
pub const SECURE: u32 = 1 << 22;
pub const IREGION_VALID: u32 = 1 << 23;

/// What the current state's MPU, and in Secure state the SAU and IDAU, say about `address`.
pub fn tt(address: usize) -> u32 {
    let response: u32;
    // SAFETY: only asks the attribution units; it accesses nothing.
    unsafe {
        asm!("tt {r}, {a}", r = out(reg) response, a = in(reg) address, options(nomem, nostack, preserves_flags))
    };
    response
}

/// As `tt`, but with the Non-secure MPU and Non-secure privilege: what Non-secure state may do there.
#[cfg(CONFIG_TRUSTED_EXECUTION_SECURE)]
pub fn tta(address: usize) -> u32 {
    let response: u32;
    // SAFETY: as in `tt`. TTA is only defined in Secure state, which is what this build is for.
    unsafe {
        asm!("tta {r}, {a}", r = out(reg) response, a = in(reg) address, options(nomem, nostack, preserves_flags))
    };
    response
}

/// Whether privileged Non-secure state could itself read (or with `write`, write) all of
/// `address..address + len`: both ends in the same regions of every unit, and Non-secure and
/// permitted there. A Secure entry point checks every pointer it's given with this, or it would
/// read or write Secure memory on the caller's behalf.
#[cfg(CONFIG_TRUSTED_EXECUTION_SECURE)]
pub fn nonsecure_may_access(address: usize, len: usize, write: bool) -> bool {
    if len == 0 {
        return true;
    }
    let Some(last) = address.checked_add(len - 1) else {
        return false;
    };
    let (first, end) = (tta(address), tta(last));
    // The region numbers, and whether each is valid, have to be the same at both ends, so that
    // nothing in between can be different.
    let regions = 0xff00_ffff_u32 | MREGION_VALID | SREGION_VALID | IREGION_VALID;
    let wanted = if write { NONSECURE_READ_WRITE } else { NONSECURE_READ };
    first & regions == end & regions && first & wanted != 0 && end & wanted != 0
}
