//! PSCI, by the conduit the devicetree's `psci` node names: `hvc` to what's at the level above the
//! kernel, `smc` to EL3. On QEMU's `virt` QEMU itself answers whichever level is the first one it hasn't
//! given the guest; under `virt,secure=on` it's the EL3 code at the start of the arm64 port.

use super::Error;
use core::arch::asm;
use hermes_dt::labels::psci::METHOD;

const fn same(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    let mut i = 0;
    while i < a.len() {
        if a[i] != b[i] {
            return false;
        }
        i += 1;
    }
    true
}

/// Whether calls are by `hvc`, rather than `smc`.
const HVC: bool = same(METHOD, "hvc");
const _: () = assert!(HVC || same(METHOD, "smc"), "the psci node's method is hvc or smc");

const PSCI_VERSION: u32 = 0x8400_0000;
const CPU_OFF: u32 = 0x8400_0002;
/// The SMC64 call on AArch64, as the entry point is a 64-bit address; the SMC32 one on 32-bit Arm.
#[cfg(target_arch = "aarch64")]
const CPU_ON: u32 = 0xc400_0003;
#[cfg(target_arch = "arm")]
const CPU_ON: u32 = 0x8400_0003;
const SYSTEM_OFF: u32 = 0x8400_0008;
const SYSTEM_RESET: u32 = 0x8400_0009;

/// One call, with up to three arguments, and what came back in the first register.
#[cfg(target_arch = "aarch64")]
fn call(function: u32, a1: usize, a2: usize, a3: usize) -> isize {
    let result: isize;
    // SAFETY: a firmware call. What it does is what PSCI says `function` does, which each caller's
    // arguments make safe. SMCCC 1.0 lets it change x0 to x17, which are all marked so.
    unsafe {
        if HVC {
            asm!("hvc #0", inlateout("x0") function as usize => result, inlateout("x1") a1 => _,
                 inlateout("x2") a2 => _, inlateout("x3") a3 => _, out("x4") _, out("x5") _, out("x6") _,
                 out("x7") _, out("x8") _, out("x9") _, out("x10") _, out("x11") _, out("x12") _,
                 out("x13") _, out("x14") _, out("x15") _, out("x16") _, out("x17") _);
        } else {
            asm!("smc #0", inlateout("x0") function as usize => result, inlateout("x1") a1 => _,
                 inlateout("x2") a2 => _, inlateout("x3") a3 => _, out("x4") _, out("x5") _, out("x6") _,
                 out("x7") _, out("x8") _, out("x9") _, out("x10") _, out("x11") _, out("x12") _,
                 out("x13") _, out("x14") _, out("x15") _, out("x16") _, out("x17") _);
        }
    }
    result
}

/// As above, with the two instructions spelled out, as the target's assembler doesn't take them.
#[cfg(target_arch = "arm")]
fn call(function: u32, a1: usize, a2: usize, a3: usize) -> isize {
    let result: isize;
    // SAFETY: as above. On AArch32, SMCCC lets it change r0 to r3 only.
    unsafe {
        if HVC {
            asm!(".inst 0xe1400070", inlateout("r0") function as usize => result, inlateout("r1") a1 => _,
                 inlateout("r2") a2 => _, inlateout("r3") a3 => _);
        } else {
            asm!(".inst 0xe1600070", inlateout("r0") function as usize => result, inlateout("r1") a1 => _,
                 inlateout("r2") a2 => _, inlateout("r3") a3 => _);
        }
    }
    result
}

fn error(code: isize) -> Error {
    match code {
        -1 => Error::NotSupported,
        -2 => Error::InvalidParameters,
        -3 => Error::Denied,
        // ALREADY_ON, and ON_PENDING.
        -4 | -5 => Error::AlreadyOn,
        -9 => Error::InvalidAddress,
        other => Error::Other(other),
    }
}

/// PSCI's version, major in the top half and minor in the bottom.
pub fn version() -> u32 {
    call(PSCI_VERSION, 0, 0, 0) as u32
}

/// Starts the CPU whose MPIDR affinity is `cpu` at `entry`, at the kernel's level with its MMU off,
/// with `context` in its first register.
///
/// # Safety
///
/// `entry` is kernel code that expects to be started this way: on that CPU, at the kernel's privilege
/// with translation off, and `context` as its first register says. Whatever `context` gives it, a stack
/// above all, is free and that CPU's alone from now on. A CPU started anywhere else runs whatever is
/// there with the kernel's privilege.
pub unsafe fn cpu_on(cpu: usize, entry: usize, context: usize) -> Result<(), Error> {
    match call(CPU_ON, cpu, entry, context) {
        0 => Ok(()),
        code => Err(error(code)),
    }
}

/// Turns this CPU off. Only comes back if it couldn't.
pub fn cpu_off() -> Error {
    error(call(CPU_OFF, 0, 0, 0))
}

/// Resets the machine. PSCI's warm reset is an optional extra, which QEMU doesn't have, so the kinds
/// are the same. Only comes back if it couldn't.
pub fn system_reset(_warm: bool) -> Error {
    error(call(SYSTEM_RESET, 0, 0, 0))
}

/// Turns the machine off. Only comes back if it couldn't.
pub fn system_off() -> Error {
    error(call(SYSTEM_OFF, 0, 0, 0))
}
