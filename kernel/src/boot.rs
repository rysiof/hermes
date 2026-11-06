//! Cold and warm boots, resets, and what survives them.
//!
//! ```ignore
//! match hermes::boot::reason() {
//!     BootReason::PowerOn => println!("first boot"),
//!     BootReason::SoftwareWarm => println!("reboot number {}", hermes::boot::warm_boots()),
//!     _ => {}
//! }
//! hermes::boot::retained_mem::write(0, b"remember this")?;
//! hermes::boot::sys_reboot(ResetKind::Warm);
//! ```
//!
//! None of the boards has a reset cause register, so everything here comes from retained RAM: a
//! block at the top of RAM that boot doesn't clear, with a checksum to say whether to believe it.

use crate::lock::{KCell, KernelGuard, Token};
use crate::{Arch, Cpu, ResetKind};
use hermes_kcore::retained;
pub use hermes_kcore::retained::{BootInfo, BootKind, BootReason};

const WORDS: usize = hermes_config::RETAINED_RAM_SIZE as usize / 4;
const _: () = assert!(WORDS >= retained::MIN_WORDS, "CONFIG_RETAINED_RAM_SIZE is too small");

#[cfg(not(CONFIG_ARCH_POSIX))]
fn region() -> *mut u32 {
    unsafe extern "C" {
        // Only the address matters, so the type is an opaque placeholder.
        static mut __retained_start: u8;
    }
    (&raw mut __retained_start).cast()
}

#[cfg(CONFIG_ARCH_POSIX)]
fn region() -> *mut u32 {
    hermes_arch::retained_region(WORDS * 4).cast()
}

/// Retained RAM. A `Token` is needed to reach it, so it's only touched with interrupts masked.
fn block(_token: &mut Token) -> &mut [u32] {
    // SAFETY: the linker script (or the simulator) sets this memory aside, aligned, for this alone,
    // and the `&mut Token` borrow keeps openings exclusive, as in `KCell`. RAM can hold anything,
    // and every value of a u32 is valid.
    unsafe { core::slice::from_raw_parts_mut(region(), WORDS) }
}

static INFO: KCell<BootInfo> = KCell::new(BootInfo {
    kind: BootKind::Cold,
    reason: BootReason::PowerOn,
    warm_boots: 0,
});

pub(crate) fn init() {
    let mut guard = KernelGuard::lock();
    let info = retained::on_boot(block(&mut guard.token));
    *INFO.get(&mut guard.token) = info;
}

fn info() -> BootInfo {
    let mut guard = KernelGuard::lock();
    *INFO.get(&mut guard.token)
}

/// Whether anything from before this boot could be trusted.
pub fn kind() -> BootKind {
    info().kind
}

/// Why this boot happened, as well as can be told.
pub fn reason() -> BootReason {
    info().reason
}

/// Warm boots since the last cold one.
pub fn warm_boots() -> u32 {
    info().warm_boots
}

/// Resets the machine, for real, and starts again. After `Warm`, retained RAM is still there and
/// [`reason`] says `SoftwareWarm`. After `Cold` it's as if the power had been off: retained RAM is
/// wiped first, in case the board's reset doesn't lose it.
pub fn sys_reboot(kind: ResetKind) -> ! {
    // Never undone. Nothing else should run between this and the reset.
    let mut guard = KernelGuard::lock();
    match kind {
        ResetKind::Warm => retained::request_warm(block(&mut guard.token)),
        ResetKind::Cold => retained::request_cold(block(&mut guard.token)),
    }
    crate::console::drain();
    Cpu::reset(kind)
}

/// Starts another image at `entry`, as a bootloader does once it's loaded and checked one: the console
/// emptied, interrupts masked and every line disabled, then the port puts the CPU as near as it can to how
/// reset leaves it, and jumps. A port that can't ends the image with a failure.
///
/// # Safety
/// `entry` has to be the entry point of a whole image, already in memory where it was linked to run, that
/// starts as from reset. Nothing of this image is used again, so the new one may have its memory.
pub unsafe fn chain_load(entry: usize) -> ! {
    crate::console::drain();
    let _guard = KernelGuard::lock();
    crate::irq::disable_all();
    // SAFETY: as the caller promises.
    unsafe { Cpu::boot_image(entry) }
}

/// Turns the machine off, with no notifiers and no devices told. `pm::system::soft_off` does those
/// first. Never returns: if the board can't, the image ends with a failure.
pub fn power_off() -> ! {
    let _guard = KernelGuard::lock();
    Cpu::power_off()
}

/// The application's share of retained RAM, as Zephyr's `retained_mem` class gives it. It's zeroes after a
/// cold boot. Optional: `CONFIG_RETAINED_MEM`, on unless turned off.
#[cfg(CONFIG_RETAINED_MEM)]
pub mod retained_mem {
    use super::*;

    /// How many bytes there are.
    pub fn capacity() -> usize {
        (WORDS - retained::MIN_WORDS) * 4
    }

    /// Why a read or write didn't happen.
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub struct OutOfRange;

    /// Copies out `out.len()` bytes from `offset`.
    pub fn read(offset: usize, out: &mut [u8]) -> Result<(), OutOfRange> {
        let mut guard = KernelGuard::lock();
        retained::read(block(&mut guard.token), offset, out).ok_or(OutOfRange)
    }

    /// Copies in `bytes` at `offset`, and updates the checksum. With interrupts masked for the time
    /// that takes, which is short at this size, as it's bitwise over the whole block.
    pub fn write(offset: usize, bytes: &[u8]) -> Result<(), OutOfRange> {
        let mut guard = KernelGuard::lock();
        retained::write(block(&mut guard.token), offset, bytes).ok_or(OutOfRange)
    }

    /// Flips a bit behind the checksum's back, as a failing memory would. For tests.
    #[doc(hidden)]
    pub fn damage() {
        let mut guard = KernelGuard::lock();
        block(&mut guard.token)[retained::MIN_WORDS - 1] ^= 1;
    }
}
