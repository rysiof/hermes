//! The command line the loader gave, QEMU's `-append`, by PVH's start_info: what `DYNAMIC_BOOTARGS` hands
//! C's `main`. It's copied out before anything can have used the low memory it's in, and kept.

use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicUsize, Ordering};

unsafe extern "C" {
    /// Set by `_start` from ebx, where PVH leaves it.
    static __pvh_start_info: u64;
}

const MAGIC: u32 = 0x336e_c578;
/// Where in start_info the command line's physical address is, after the magic, version, flags, module
/// count and the modules' address.
const CMDLINE_PADDR: usize = 24;
const SIZE: usize = hermes_config::BOOTARGS_ARGS_BUFFER_SIZE as usize;

struct Buffer(UnsafeCell<[u8; SIZE]>);

// SAFETY: written once by `capture`, on the boot CPU before anything else runs, and only read after.
unsafe impl Sync for Buffer {}

static COPY: Buffer = Buffer(UnsafeCell::new([0; SIZE]));
static LENGTH: AtomicUsize = AtomicUsize::new(0);

/// Copies the command line out, if PVH gave one. Call once, first thing, on the boot CPU.
pub fn capture() {
    // SAFETY: `_start` wrote it, and nothing writes it since.
    let info = unsafe { (&raw const __pvh_start_info).read_volatile() } as usize;
    if info == 0 {
        return;
    }
    // SAFETY: the boot map identity-maps the low 4 GiB, where QEMU puts start_info and what it points at,
    // and nothing has been put there yet.
    unsafe {
        let base = info as *const u8;
        if base.cast::<u32>().read_volatile() != MAGIC {
            return;
        }
        let line = base.add(CMDLINE_PADDR).cast::<u64>().read_unaligned() as usize as *const u8;
        if line.is_null() {
            return;
        }
        let copy = &mut *COPY.0.get();
        let mut length = 0;
        while length < SIZE - 1 {
            let byte = line.add(length).read_volatile();
            if byte == 0 {
                break;
            }
            copy[length] = byte;
            length += 1;
        }
        LENGTH.store(length, Ordering::Release);
    }
}

/// The command line `capture` found, empty if none.
pub fn boot_cmdline() -> &'static [u8] {
    let length = LENGTH.load(Ordering::Acquire);
    // SAFETY: written before `LENGTH` said how much, and never again.
    let copy: &'static [u8; SIZE] = unsafe { &*COPY.0.get() };
    &copy[..length]
}
