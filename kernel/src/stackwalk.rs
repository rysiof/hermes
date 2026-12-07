//! Walking the current stack, Zephyr's `arch_stack_walk` (`ARCH_STACKWALK`), on AArch64, RISC-V and x86-64,
//! and with `EXCEPTION_STACK_TRACE` a backtrace printed by a panic or a fatal CPU exception.
//!
//! Everything built with the configuration's cfgs keeps a frame pointer (`FRAME_POINTER`, which this
//! selects), so the frames are a list `kcore::stackwalk` follows from the caller's. Only the image's RAM is
//! read, a word at a time. Rust's prebuilt `core` isn't rebuilt, and can use the frame pointer's register
//! for something else, so a walk through its frames can end there: never past RAM, by the checks.
//!
//! A backtrace is addresses, one a line, as `  #N 0x...`: the test runner looks each up in the image's
//! symbols on the host, as there are none in the image.

use hermes_kcore::stackwalk::Layout;

#[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
const LAYOUT: Layout = Layout::RECORD_AT_FP;
#[cfg(any(target_arch = "riscv32", target_arch = "riscv64"))]
const LAYOUT: Layout = Layout::RECORD_BELOW_FP;

const MAX_FRAMES: usize = hermes_config::STACKWALK_MAX_FRAMES as usize;

/// The frame pointer of whoever calls this: it's inlined, so it's theirs.
#[inline(always)]
fn frame_pointer() -> usize {
    let fp: usize;
    // SAFETY: reads a register, and nothing else.
    #[cfg(target_arch = "aarch64")]
    unsafe {
        core::arch::asm!("mov {}, x29", out(reg) fp, options(nomem, nostack, preserves_flags))
    };
    // SAFETY: as above.
    #[cfg(target_arch = "x86_64")]
    unsafe {
        core::arch::asm!("mov {}, rbp", out(reg) fp, options(nomem, nostack, preserves_flags))
    };
    // SAFETY: as above.
    #[cfg(any(target_arch = "riscv32", target_arch = "riscv64"))]
    unsafe {
        core::arch::asm!("mv {}, s0", out(reg) fp, options(nomem, nostack, preserves_flags))
    };
    fp
}

/// Whether a word there is in the image's own RAM, where every stack is: from its data to the end of the
/// heap.
fn in_ram(address: usize) -> bool {
    unsafe extern "C" {
        // Only the addresses matter, so the type is an opaque placeholder.
        static __data_start: u8;
        static __retained_start: u8;
    }
    let start = &raw const __data_start as usize;
    let end = &raw const __retained_start as usize;
    address >= start && address.checked_add(size_of::<usize>()).is_some_and(|last| last <= end)
}

/// A word of RAM. Only ever given what `in_ram` has said yes to, aligned, by `kcore::stackwalk::walk`.
fn read_word(address: usize) -> usize {
    assert!(
        in_ram(address) && address.is_multiple_of(size_of::<usize>()),
        "a stack walk off the stack"
    );
    // SAFETY: an aligned word of the image's RAM, by the check above, which can always be read.
    unsafe { (address as *const usize).read_volatile() }
}

fn walk_from(fp: usize, frame: impl FnMut(usize) -> bool) -> usize {
    hermes_kcore::stackwalk::walk(fp, LAYOUT, MAX_FRAMES, in_ram, read_word, frame)
}

/// Calls `frame` with the return address of each frame from the caller's up, until it says no or the walk
/// ends, and says how many there were: `arch_stack_walk` for the current thread.
#[inline(never)]
pub fn walk(frame: impl FnMut(usize) -> bool) -> usize {
    // Not a tail call, which would give up this frame, the walk's start, before it's read.
    core::hint::black_box(walk_from(frame_pointer(), frame))
}

/// Where a fatal exception was, and the frame pointer it left, for the backtrace the panic it becomes prints.
#[cfg(CONFIG_EXCEPTION_STACK_TRACE)]
static FAULT: [core::sync::atomic::AtomicUsize; 2] = [const { core::sync::atomic::AtomicUsize::new(0) }; 2];

/// Notes a fatal exception at `pc`. Inlined into the function the trap called, whose own frame record holds
/// the frame pointer the trap found, as no port's trap path changes it, though it changes stacks.
#[cfg(CONFIG_EXCEPTION_STACK_TRACE)]
#[inline(always)]
pub(crate) fn note_fault(pc: usize) {
    use core::sync::atomic::Ordering::Relaxed;
    let fp = frame_pointer();
    let mut interrupted = 0;
    walk_record(fp, |previous| interrupted = previous);
    FAULT[0].store(pc, Relaxed);
    FAULT[1].store(interrupted, Relaxed);
}

/// The caller's frame pointer in the record at `fp`, if it's on the stack.
#[cfg(CONFIG_EXCEPTION_STACK_TRACE)]
fn walk_record(fp: usize, found: impl FnOnce(usize)) {
    if let Some(at) = fp.checked_add_signed(LAYOUT.previous)
        && in_ram(at)
        && at.is_multiple_of(size_of::<usize>())
    {
        found(read_word(at));
    }
}

/// Prints a backtrace: from a fatal exception's address and the frames it interrupted, if there was one, and
/// otherwise from the caller's.
#[cfg(CONFIG_EXCEPTION_STACK_TRACE)]
pub(crate) fn print_backtrace() {
    use core::sync::atomic::Ordering::Relaxed;
    crate::println!("backtrace:");
    let mut index = 0;
    let mut frame = |ret: usize| {
        crate::println!("  #{} {:#x}", index, ret);
        index += 1;
        true
    };
    let pc = FAULT[0].load(Relaxed);
    if pc != 0 {
        frame(pc);
        walk_from(FAULT[1].load(Relaxed), frame);
    } else {
        walk(frame);
    }
}
