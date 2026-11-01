//! Xtensa port, on QEMU's `sim` with a dc233c, in the kernel's mode throughout, with the MMU as reset
//! leaves it, which is the identity. It's the call0 ABI rather than the usual windowed one, which
//! the compiler has by being told not to have windows. That's a choice: see §7.26 of the design.
//!
//! It has no user mode: that'd want the TLB refilled from tables by software, which is a port of its own.
//! Stable Rust has no `asm!` for this architecture, so everything that needs an instruction is
//! a function in `port.s`, which LLVM's assembler makes into a library of this crate's.
#![no_std]

use hermes_arch_api::cache::Cache;
use hermes_arch_api::{Arch, Context, ExitCode, ResetKind, hermes_pick_switch};

#[link(name = "hermes_xtensa_asm", kind = "static")]
unsafe extern "C" {
    fn __thread_start();
    fn hermes_switch(from: *mut Context, to: *const Context);
    fn hermes_xtensa_irq_lock() -> usize;
    fn hermes_xtensa_irq_restore(key: usize);
    fn hermes_xtensa_idle_wait();
    fn hermes_xtensa_read_intenable() -> u32;
    fn hermes_xtensa_write_intenable(value: u32);
    fn hermes_xtensa_write_intset(value: u32);
    fn hermes_xtensa_write_intclear(value: u32);
    fn hermes_xtensa_read_ccount() -> u32;
    fn hermes_xtensa_write_ccount(value: u32);
    fn hermes_xtensa_write_ccompare0(value: u32);
    fn hermes_xtensa_isync();
    fn hermes_xtensa_simcall(what: usize, a: usize, b: usize, c: usize) -> usize;
    fn hermes_xtensa_probe_preempt(seed: usize, iterations: usize) -> usize;
    fn hermes_xtensa_probe_clobber();
    fn hermes_xtensa_probe_switch(seed: usize, f: extern "C" fn()) -> usize;
}

/// With interrupts masked.
pub fn set_line_enabled(line: u32, enabled: bool) {
    // SAFETY: only changes which lines interrupt, and interrupts are masked, so nothing's in between.
    unsafe {
        let mask = hermes_xtensa_read_intenable();
        hermes_xtensa_write_intenable(if enabled { mask | 1 << line } else { mask & !(1 << line) });
    }
}

/// Makes a software line pending.
pub fn raise_line(line: u32) {
    // SAFETY: only sets a line that's software's to set.
    unsafe { hermes_xtensa_write_intset(1 << line) };
}

/// Clears a line's pending bit, if it's one with such a thing.
pub fn clear_line(line: u32) {
    // SAFETY: does nothing to a line that's level triggered.
    unsafe { hermes_xtensa_write_intclear(1 << line) };
}

/// The free-running counter that the timer's compare register compares with.
pub fn ccount() -> u32 {
    // SAFETY: only reads a register.
    unsafe { hermes_xtensa_read_ccount() }
}

pub fn set_ccount(value: u32) {
    // SAFETY: nothing but the kernel's timer uses it.
    unsafe { hermes_xtensa_write_ccount(value) };
}

/// The timer's next interrupt, which writing this clears any pending one of.
pub fn set_ccompare(value: u32) {
    // SAFETY: nothing but the kernel's timer uses it.
    unsafe { hermes_xtensa_write_ccompare0(value) };
}

const SYS_EXIT: usize = 1;
const SYS_WRITE: usize = 4;
const STDOUT: usize = 1;

/// By what QEMU has `sim` do, which is all the console the machine has.
pub fn console_write(byte: u8) {
    let byte = [byte];
    // SAFETY: QEMU reads the one byte, and it's there.
    unsafe { hermes_xtensa_simcall(SYS_WRITE, STDOUT, byte.as_ptr() as usize, 1) };
}

const SWITCH_FRAME: usize = 32;
const WORD: usize = size_of::<usize>();
const A12_SLOT: usize = 1;

pub struct Cpu;

// SAFETY: as for the other ports: the assembly in `port.s` follows the contract on each method.
unsafe impl Arch for Cpu {
    type IrqKey = usize;

    /// Nothing that isn't done by `_start`, as exceptions can't wait for this to go to the right place.
    fn init() {}

    fn irq_lock() -> usize {
        // SAFETY: only raises the interrupt level.
        unsafe { hermes_xtensa_irq_lock() }
    }

    fn irq_unlock(key: usize) {
        // SAFETY: only puts back the processor state as it was, which on this port has nothing else in it
        // that could have changed since.
        unsafe { hermes_xtensa_irq_restore(key) };
    }

    fn irq_enable() {
        // SAFETY: the interrupt level is all that this has in it that isn't always zero.
        unsafe { hermes_xtensa_irq_restore(0) };
    }

    fn init_context(stack_top: *mut u8, arg: usize) -> Context {
        let sp = (stack_top as usize & !15) - SWITCH_FRAME;
        let frame = sp as *mut usize;
        // SAFETY: the caller owns the stack, and the frame fits below its top.
        unsafe {
            frame.write_bytes(0, SWITCH_FRAME / WORD);
            frame.write(__thread_start as *const () as usize);
            frame.add(A12_SLOT).write(arg);
        }
        Context { sp }
    }

    unsafe fn enter_user(_pc: usize, _arg: usize, _user_sp: usize, _kernel_sp: usize) -> ! {
        unreachable!("this port has no user mode: CONFIG_USERSPACE isn't set")
    }

    fn set_kernel_stack(_kernel_sp: usize) {}

    /// With the MMU as it's left at reset, nothing here is cached. So there's only this CPU's own
    /// fetching to wait for.
    fn sync_icache(_start: usize, _size: usize) {
        // SAFETY: only waits.
        unsafe { hermes_xtensa_isync() };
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
        // SAFETY: see the function: an interrupt that's already pending isn't lost.
        unsafe { hermes_xtensa_idle_wait() };
    }

    fn cycle_count() -> u64 {
        ccount() as u64
    }

    fn exit(code: ExitCode) -> ! {
        let status = match code {
            ExitCode::Success => 0,
            ExitCode::Failure => 1,
        };
        // SAFETY: a semihosting call, for QEMU to end with this status.
        unsafe { hermes_xtensa_simcall(SYS_EXIT, status, 0, 0) };
        loop {
            core::hint::spin_loop();
        }
    }

    /// QEMU's `sim` has nothing that resets it.
    fn reset(_kind: ResetKind) -> ! {
        Self::exit(ExitCode::Failure)
    }

    /// As far as anything has one here: it stops the machine, and with QEMU, QEMU.
    fn power_off() -> ! {
        Self::exit(ExitCode::Success)
    }

    fn probe_regs_survive_preemption(seed: usize, iterations: usize) -> bool {
        // SAFETY: saves and restores what the ABI says it must, and only then fills them.
        unsafe { hermes_xtensa_probe_preempt(seed, iterations) != 0 }
    }

    fn probe_clobber_caller_saved() {
        // SAFETY: only touches what a call may.
        unsafe { hermes_xtensa_probe_clobber() };
    }

    fn probe_regs_survive_switch(seed: usize, f: extern "C" fn()) -> bool {
        // SAFETY: as for the other probes, and `f` follows the C ABI.
        unsafe { hermes_xtensa_probe_switch(seed, f) != 0 }
    }
}

/// With the MMU as it's left at reset, there's nothing here that's cached, and `CPU_HAS_DCACHE` isn't set.
// SAFETY: says it has none, by the trait's defaults.
unsafe impl Cache for Cpu {}
