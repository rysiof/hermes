//! RISC-V's Supervisor Binary Interface, as the kernel in supervisor mode asks firmware in machine
//! mode, such as OpenSBI, for what only machine mode can do. `ecall` with the extension in a7, the
//! function in a6 and arguments from a0; the error comes back in a0 and the value in a1.
//!
//! `RISCV_S_MODE_EXTERNAL_SBI` has the port use the TIME and IPI extensions; `PM_CPU_OPS_SBI` is the
//! class's side: HSM's hart_start and hart_stop, and SRST's system_reset.

#[cfg(CONFIG_PM_CPU_OPS_SBI)]
use super::Error;
use core::arch::asm;

const EXT_BASE: usize = 0x10;
const EXT_TIME: usize = 0x5449_4d45;
const EXT_IPI: usize = 0x0073_5049;
#[cfg(CONFIG_PM_CPU_OPS_SBI)]
const EXT_HSM: usize = 0x0048_534d;
#[cfg(CONFIG_PM_CPU_OPS_SBI)]
const EXT_SRST: usize = 0x5352_5354;

/// One call, and the error and value that came back. Not for outside the crate, which has the typed calls
/// below: HSM's hart_start, by this, could start a hart anywhere.
fn ecall(extension: usize, function: usize, a0: usize, a1: usize, a2: usize) -> (isize, usize) {
    let (error, value): (isize, usize);
    // SAFETY: a call to the firmware, which changes nothing of supervisor mode's but a0 and a1, and does
    // what the SBI says the call does, which each caller's arguments make safe.
    unsafe {
        asm!("ecall", inlateout("a0") a0 => error, inlateout("a1") a1 => value, in("a2") a2,
             in("a6") function, in("a7") extension, options(nostack));
    }
    (error, value)
}

/// The SBI's version, major in bits 24 to 30 and minor below.
pub fn version() -> u32 {
    ecall(EXT_BASE, 0, 0, 0, 0).1 as u32
}

/// Whether the firmware has `extension`.
pub fn probe(extension: usize) -> bool {
    ecall(EXT_BASE, 3, extension, 0, 0).1 != 0
}

/// The next supervisor timer interrupt, at `time` reaching `value`, with any that's pending cleared.
pub fn set_timer(value: u64) {
    #[cfg(target_pointer_width = "64")]
    ecall(EXT_TIME, 0, value as usize, 0, 0);
    #[cfg(target_pointer_width = "32")]
    ecall(EXT_TIME, 0, value as usize, (value >> 32) as usize, 0);
}

/// Raises the supervisor software interrupt of each hart in `mask`, counted from hart `base`.
pub fn send_ipi(mask: usize, base: usize) {
    ecall(EXT_IPI, 0, mask, base, 0);
}

#[cfg(CONFIG_PM_CPU_OPS_SBI)]
fn error(code: isize) -> Error {
    match code {
        -2 => Error::NotSupported,
        -3 => Error::InvalidParameters,
        -4 => Error::Denied,
        -5 => Error::InvalidAddress,
        // ALREADY_AVAILABLE and ALREADY_STARTED.
        -6 | -7 => Error::AlreadyOn,
        other => Error::Other(other),
    }
}

/// Starts hart `hart` at `entry`, in supervisor mode with translation off, with its number in a0 and
/// `context` in a1.
///
/// # Safety
///
/// `entry` is kernel code that expects to be started this way: on that CPU, at the kernel's privilege
/// with translation off, and `context` as its first register says. Whatever `context` gives it, a stack
/// above all, is free and that CPU's alone from now on. A CPU started anywhere else runs whatever is
/// there with the kernel's privilege.
#[cfg(CONFIG_PM_CPU_OPS_SBI)]
pub unsafe fn cpu_on(hart: usize, entry: usize, context: usize) -> Result<(), Error> {
    match ecall(EXT_HSM, 0, hart, entry, context).0 {
        0 => Ok(()),
        code => Err(error(code)),
    }
}

/// HSM's word for where a hart is: started, stopped, or on its way to either, or suspended.
#[cfg(CONFIG_PM_CPU_OPS_SBI)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HartState {
    Started,
    Stopped,
    StartPending,
    StopPending,
    /// Suspended, or on its way in or out of it: SBI's 4 to 6.
    Suspended,
}

/// Where hart `hart` is, by HSM's hart_get_status, or the error if it has no such hart.
#[cfg(CONFIG_PM_CPU_OPS_SBI)]
pub fn hart_state(hart: usize) -> Result<HartState, Error> {
    match ecall(EXT_HSM, 2, hart, 0, 0) {
        (0, 0) => Ok(HartState::Started),
        (0, 1) => Ok(HartState::Stopped),
        (0, 2) => Ok(HartState::StartPending),
        (0, 3) => Ok(HartState::StopPending),
        (0, _) => Ok(HartState::Suspended),
        (code, _) => Err(error(code)),
    }
}

/// Stops this hart, which the firmware then holds until it's started again. Only comes back if it
/// couldn't.
#[cfg(CONFIG_PM_CPU_OPS_SBI)]
pub fn cpu_off() -> Error {
    error(ecall(EXT_HSM, 1, 0, 0, 0).0)
}

#[cfg(CONFIG_PM_CPU_OPS_SBI)]
const RESET_SHUTDOWN: usize = 0;
#[cfg(CONFIG_PM_CPU_OPS_SBI)]
const RESET_COLD: usize = 1;
#[cfg(CONFIG_PM_CPU_OPS_SBI)]
const RESET_WARM: usize = 2;

/// Resets the machine, by SRST. Only comes back if it couldn't.
#[cfg(CONFIG_PM_CPU_OPS_SBI)]
pub fn system_reset(warm: bool) -> Error {
    error(ecall(EXT_SRST, 0, if warm { RESET_WARM } else { RESET_COLD }, 0, 0).0)
}

/// Turns the machine off, by SRST. Only comes back if it couldn't.
#[cfg(CONFIG_PM_CPU_OPS_SBI)]
pub fn system_off() -> Error {
    error(ecall(EXT_SRST, 0, RESET_SHUTDOWN, 0, 0).0)
}
