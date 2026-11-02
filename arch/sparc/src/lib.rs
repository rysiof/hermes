//! SPARC V8 port, on QEMU's `leon3_generic`, in supervisor mode throughout. With register windows, a
//! switch of threads has to write all of them to memory: see `port.s`, and §7.26 of the design.
//!
//! It has no user mode: the LEON3's SRMMU would need page tables of its own kind, which is a port of its
//! own. Stable Rust has no `asm!` for this architecture, so everything that needs an instruction is
//! a function in `port.s`, which LLVM's assembler makes into a library of this crate's.
#![no_std]

use hermes_arch_api::cache::Cache;
use hermes_arch_api::{Arch, Context, ExitCode, ResetKind, hermes_pick_switch};

#[link(name = "hermes_sparc_asm", kind = "static")]
unsafe extern "C" {
    fn __thread_start();
    fn hermes_switch(from: *mut Context, to: *const Context);
    fn hermes_sparc_irq_lock() -> usize;
    fn hermes_sparc_irq_set(level: usize);
    fn hermes_sparc_power_down();
    fn hermes_sparc_end(code: usize) -> !;
    fn hermes_sparc_sync_icache(start: usize, size: usize);
    fn hermes_sparc_probe_preempt(seed: usize, iterations: usize) -> usize;
    fn hermes_sparc_probe_clobber();
    fn hermes_sparc_probe_switch(seed: usize, f: extern "C" fn()) -> usize;
}

/// A frame of the thread's own, and one for it to go back to with nothing in it, as a `restore` from
/// a new thread's first window still reads that one in.
const CPU_FRAME: usize = 96;
const SWITCH_FRAME: usize = CPU_FRAME + 8;
const WORD: usize = size_of::<usize>();
/// Where in a frame the ins are, as `port.s` writes a window: locals then ins, and %i6 and %i7 last.
const FRAME_I0: usize = 8;
const FRAME_FP: usize = 14;
const FRAME_RETURN: usize = 15;
const SECOND_FRAME_FROM_TOP: usize = CPU_FRAME;

pub struct Cpu;

// SAFETY: as for the other ports: the assembly in `port.s` follows the contract on each method.
unsafe impl Arch for Cpu {
    type IrqKey = usize;

    /// Nothing that isn't done by `_start`, as exceptions can't wait for this to go to the right place.
    fn init() {}

    fn irq_lock() -> usize {
        // SAFETY: only raises the processor's interrupt level.
        unsafe { hermes_sparc_irq_lock() }
    }

    fn irq_unlock(key: usize) {
        // SAFETY: only sets it to what it was.
        unsafe { hermes_sparc_irq_set(key) };
    }

    fn irq_enable() {
        // SAFETY: only lowers the processor's interrupt level.
        unsafe { hermes_sparc_irq_set(0) };
    }

    fn init_context(stack_top: *mut u8, arg: usize) -> Context {
        let top = (stack_top as usize & !7) - SECOND_FRAME_FROM_TOP;
        let sp = top - SWITCH_FRAME;
        let frame = sp as *mut usize;
        // SAFETY: the caller owns the stack, and both frames fit below its top.
        unsafe {
            (sp as *mut u8).write_bytes(0, SWITCH_FRAME + CPU_FRAME);
            frame.add(FRAME_I0).write(arg);
            frame.add(FRAME_FP).write(top);
            // `ret` is to two instructions past this: one for the call and one for its delay slot.
            frame
                .add(FRAME_RETURN)
                .write(__thread_start as *const () as usize - 2 * WORD);
        }
        Context { sp }
    }

    unsafe fn enter_user(_pc: usize, _arg: usize, _user_sp: usize, _kernel_sp: usize) -> ! {
        unreachable!("this port has no user mode: CONFIG_USERSPACE isn't set")
    }

    fn set_kernel_stack(_kernel_sp: usize) {}

    fn sync_icache(start: usize, size: usize) {
        // SAFETY: only affects caches.
        unsafe { hermes_sparc_sync_icache(start, size) };
    }

    fn probe_privileged_operation() {
        // There's no less privileged mode for this to fail in.
    }

    fn reschedule() {
        let mut pair = [core::ptr::null_mut(); 2];
        // SAFETY: interrupts are masked per this method's contract, and the kernel
        // returns contexts that outlive the switch.
        unsafe {
            if hermes_pick_switch(&mut pair) {
                hermes_switch(pair[0], pair[1]);
            }
        }
    }

    fn idle_wait() {
        // SAFETY: wakes for an interrupt that's pending, masked or not, so one that arrived before this
        // point isn't lost.
        unsafe { hermes_sparc_power_down() };
    }

    fn cycle_count() -> u64 {
        const COUNTER: usize = 0x20;
        // SAFETY: only reads the timer's free-running counter, which counts down.
        !unsafe { ((hermes_dt::chosen::timer::REG_ADDR + COUNTER) as *const u32).read_volatile() } as u64
    }

    fn exit(code: ExitCode) -> ! {
        let failed = match code {
            ExitCode::Success => 0,
            ExitCode::Failure => 1,
        };
        // SAFETY: ends the machine.
        unsafe { hermes_sparc_end(failed) }
    }

    /// QEMU's LEON3 has nothing that resets it.
    fn reset(_kind: ResetKind) -> ! {
        Self::exit(ExitCode::Failure)
    }

    /// As far as anything has one here: it stops the machine, and with QEMU, QEMU.
    fn power_off() -> ! {
        Self::exit(ExitCode::Success)
    }

    fn probe_regs_survive_preemption(seed: usize, iterations: usize) -> bool {
        // SAFETY: a window of its own, and it puts back the globals.
        unsafe { hermes_sparc_probe_preempt(seed, iterations) != 0 }
    }

    fn probe_clobber_caller_saved() {
        // SAFETY: only touches what a call may.
        unsafe { hermes_sparc_probe_clobber() };
    }

    fn probe_regs_survive_switch(seed: usize, f: extern "C" fn()) -> bool {
        // SAFETY: as for the other probes, and `f` follows the C ABI.
        unsafe { hermes_sparc_probe_switch(seed, f) != 0 }
    }
}

/// QEMU has no cache model for these, and neither has this: `CPU_HAS_DCACHE` isn't set. A real LEON3 has
/// them, snooping or not, for a real port to see to.
// SAFETY: says it has none, by the trait's defaults.
unsafe impl Cache for Cpu {}
