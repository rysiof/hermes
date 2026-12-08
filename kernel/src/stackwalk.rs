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

#[allow(unused_imports)]
use crate::Arch;
use core::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use hermes_kcore::stackwalk::{Bounds, Layout};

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

const CPUS: usize = hermes_config::MP_MAX_NUM_CPUS as usize;

/// The stack of the thread on each CPU, as `[guard, usable, top]`: from `guard` to `usable` is its canary and
/// the memory protection's stack guard, which can't be read, and from `usable` to `top` is what it uses. Set
/// at each switch, and read here with no lock, as a panic can come with another CPU holding it.
static RUNNING_STACK: [[AtomicUsize; 3]; CPUS] = [const { [const { AtomicUsize::new(0) }; 3] }; CPUS];

/// A thread whose stack is `guard..top`, the first `usable - guard` bytes of it not to be touched, is going on
/// this CPU.
pub(crate) fn note_stack(cpu: usize, guard: usize, usable: usize, top: usize) {
    let stack = &RUNNING_STACK[cpu];
    stack[0].store(guard, Relaxed);
    stack[1].store(usable, Relaxed);
    stack[2].store(top, Relaxed);
}

/// What a walk may read, as a stack: the current thread's own, wherever that is, mapped stacks included; or
/// anywhere in the image's own RAM, where the interrupt stacks and every static stack are, but never in the
/// current thread's guard, which would fault. Taken once, at the start, with interrupts masked: a thread
/// moved to another CPU mid-walk is still walking its own stack, not what that CPU's running now.
fn bounds() -> Bounds {
    unsafe extern "C" {
        // Only the addresses matter, so the type is an opaque placeholder.
        static __data_start: u8;
        static __retained_start: u8;
    }
    let key = crate::Cpu::irq_lock();
    let stack = &RUNNING_STACK[crate::Cpu::cpu_id()];
    let bounds = Bounds {
        guard: stack[0].load(Relaxed),
        usable: stack[1].load(Relaxed),
        top: stack[2].load(Relaxed),
        ram: (&raw const __data_start as usize, &raw const __retained_start as usize),
    };
    crate::Cpu::irq_unlock(key);
    bounds
}

/// A word of RAM. Only ever given what `bounds` has said yes to, aligned, by `kcore::stackwalk::walk`.
fn read_word(bounds: &Bounds, address: usize) -> usize {
    assert!(
        bounds.readable(address) && address.is_multiple_of(size_of::<usize>()),
        "a stack walk off the stack"
    );
    // SAFETY: an aligned word of the image's RAM, by the check above, which can always be read.
    unsafe { (address as *const usize).read_volatile() }
}

fn walk_from(fp: usize, frame: impl FnMut(usize) -> bool) -> usize {
    let bounds = bounds();
    hermes_kcore::stackwalk::walk(
        fp,
        LAYOUT,
        MAX_FRAMES,
        |address| bounds.readable(address),
        |address| read_word(&bounds, address),
        frame,
    )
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
static FAULT: [[AtomicUsize; 2]; CPUS] = [const { [const { AtomicUsize::new(0) }; 2] }; CPUS];

/// Notes a fatal exception at `pc`. Inlined into the function the trap called, whose own frame record holds
/// the frame pointer the trap found, as no port's trap path changes it, though it changes stacks.
#[cfg(CONFIG_EXCEPTION_STACK_TRACE)]
#[inline(always)]
pub(crate) fn note_fault(pc: usize) {
    let fp = frame_pointer();
    let mut interrupted = 0;
    walk_record(fp, |previous| interrupted = previous);
    let fault = &FAULT[crate::Cpu::cpu_id()];
    fault[0].store(pc, Relaxed);
    fault[1].store(interrupted, Relaxed);
}

/// The caller's frame pointer in the record at `fp`, if it's on the stack.
#[cfg(CONFIG_EXCEPTION_STACK_TRACE)]
fn walk_record(fp: usize, found: impl FnOnce(usize)) {
    let bounds = bounds();
    if let Some(at) = fp.checked_add_signed(LAYOUT.previous)
        && bounds.readable(at)
        && at.is_multiple_of(size_of::<usize>())
    {
        found(read_word(&bounds, at));
    }
}

/// Prints a backtrace: from a fatal exception's address and the frames it interrupted, if there was one, and
/// otherwise from the caller's.
#[cfg(CONFIG_EXCEPTION_STACK_TRACE)]
pub(crate) fn print_backtrace() {
    crate::println!("backtrace:");
    let mut index = 0;
    let mut frame = |ret: usize| {
        crate::println!("  #{} {:#x}", index, ret);
        index += 1;
        true
    };
    let fault = &FAULT[crate::Cpu::cpu_id()];
    let pc = fault[0].load(Relaxed);
    if pc != 0 {
        frame(pc);
        walk_from(fault[1].load(Relaxed), frame);
    } else {
        walk(frame);
    }
}
