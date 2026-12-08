//! `BOOTARGS`: C's `main` gets its `argc` and `argv` from boot arguments, `BOOTARGS_STRING` or, with
//! `DYNAMIC_BOOTARGS`, QEMU's `-append` by PVH on x86-64, split at spaces into words, the first being the
//! program's name. As Zephyr's, there's no quoting.

use core::cell::UnsafeCell;
use core::ffi::c_char;

const SIZE: usize = hermes_config::BOOTARGS_ARGS_BUFFER_SIZE as usize;

struct Storage {
    /// The words, each ended by a null.
    text: [u8; SIZE],
    argv: [*mut c_char; super::MAX_ARGS + 1],
}

struct Cell(UnsafeCell<Storage>);

// SAFETY: only `argv` touches it, once, on main's thread before C runs; C has it after.
unsafe impl Sync for Cell {}

static STORAGE: Cell = Cell(UnsafeCell::new(Storage {
    text: [0; SIZE],
    argv: [core::ptr::null_mut(); super::MAX_ARGS + 1],
}));

/// What the arguments are, before they're split.
fn source() -> &'static [u8] {
    #[cfg(CONFIG_DYNAMIC_BOOTARGS)]
    return hermes_arch::boot_cmdline();
    #[cfg(not(CONFIG_DYNAMIC_BOOTARGS))]
    hermes_config::BOOTARGS_STRING.as_bytes()
}

/// Splits `line` at spaces into `text`, each word null-terminated, and says where each starts: at most
/// `max` of them, and no more than fit.
pub fn split(line: &[u8], text: &mut [u8], max: usize, mut word: impl FnMut(usize)) -> usize {
    let mut at = 0;
    let mut count = 0;
    for piece in line
        .split(|byte| *byte == b' ' || *byte == b'\t')
        .filter(|piece| !piece.is_empty())
    {
        if count == max || at + piece.len() + 1 > text.len() {
            break;
        }
        text[at..at + piece.len()].copy_from_slice(piece);
        text[at + piece.len()] = 0;
        word(at);
        at += piece.len() + 1;
        count += 1;
    }
    count
}

/// The boot arguments as `argc` and `argv`, `argv` ending with a null. Called once.
pub fn argv() -> (usize, *mut *mut c_char) {
    // SAFETY: as `Cell` says, nothing else has it.
    let storage = unsafe { &mut *STORAGE.0.get() };
    let base = storage.text.as_mut_ptr();
    let mut starts = [0usize; super::MAX_ARGS];
    let mut found = 0;
    let count = split(source(), &mut storage.text, super::MAX_ARGS, |at| {
        starts[found] = at;
        found += 1;
    });
    for (slot, start) in storage.argv.iter_mut().zip(&starts[..count]) {
        // SAFETY: inside `text`, by `split`.
        *slot = unsafe { base.add(*start) }.cast();
    }
    storage.argv[count] = core::ptr::null_mut();
    (count, storage.argv.as_mut_ptr())
}
