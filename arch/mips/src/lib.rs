//! MIPS32r2 port, on QEMU's Malta with a 24Kc, in the kernel's mode throughout, on `kseg0`. It has
//! no user mode: a 24Kc would have to refill its TLB from tables by software, to map any of the image
//! for it, which is a port of its own. See §7.26 of the design.
//!
//! Stable Rust has no `asm!` for this architecture, so everything that needs an instruction is a
//! function in `port.s`, which LLVM's assembler makes into a library of this crate's.
#![no_std]

use hermes_arch_api::cache::Cache;
use hermes_arch_api::{Arch, Context, ExitCode, ResetKind, hermes_pick_switch};

#[link(name = "hermes_mips_asm", kind = "static")]
unsafe extern "C" {
    fn __thread_start();
    fn hermes_switch(from: *mut Context, to: *const Context);
    fn hermes_mips_irq_lock() -> usize;
    fn hermes_mips_irq_enable();
    fn hermes_mips_idle_wait();
    fn hermes_mips_read_status() -> u32;
    fn hermes_mips_write_status(value: u32);
    fn hermes_mips_read_cause() -> u32;
    fn hermes_mips_write_cause(value: u32);
    fn hermes_mips_read_count() -> u32;
    fn hermes_mips_write_count(value: u32);
    fn hermes_mips_write_compare(value: u32);
    fn hermes_mips_semihosting_exit(code: usize) -> !;
    fn hermes_mips_sync_icache(start: usize, size: usize);
    fn hermes_mips_probe_preempt(seed: usize, iterations: usize) -> usize;
    fn hermes_mips_probe_clobber();
    fn hermes_mips_probe_switch(seed: usize, f: extern "C" fn()) -> usize;
}

/// The bit of the status register's mask and of the cause register for a line, from 0 to 7.
const fn line_bit(line: u32) -> u32 {
    1 << (8 + line)
}

/// Whether a line can interrupt. With interrupts masked.
pub fn set_line_enabled(line: u32, enabled: bool) {
    // SAFETY: only changes which lines interrupt, and interrupts are masked, so nothing's in between.
    unsafe {
        let status = hermes_mips_read_status();
        let bit = line_bit(line);
        hermes_mips_write_status(if enabled { status | bit } else { status & !bit });
    }
}

/// Sets or clears one of the two software lines, 0 and 1. With interrupts masked.
pub fn set_soft_line(line: u32, pending: bool) {
    // SAFETY: of what's writable in the cause register, only these two bits are ever set.
    unsafe {
        let cause = hermes_mips_read_cause();
        let bit = line_bit(line);
        hermes_mips_write_cause(if pending { cause | bit } else { cause & !bit });
    }
}

/// The free-running counter that the timer's compare register compares with.
pub fn count() -> u32 {
    // SAFETY: only reads a register.
    unsafe { hermes_mips_read_count() }
}

pub fn set_count(value: u32) {
    // SAFETY: nothing but the kernel's timer uses it.
    unsafe { hermes_mips_write_count(value) };
}

/// The timer's next interrupt, which writing this clears any pending one of.
pub fn set_compare(value: u32) {
    // SAFETY: nothing but the kernel's timer uses it.
    unsafe { hermes_mips_write_compare(value) };
}

/// Malta's FPGA has a register that resets the board on this value.
const SOFTRES: *mut u32 = 0xbf00_0500 as *mut u32;
const SOFTRES_RESET: u32 = 0x42;

const SWITCH_FRAME: usize = 48;

pub struct Cpu;

// SAFETY: as for the other ports: the assembly in `port.s` follows the contract on each method.
unsafe impl Arch for Cpu {
    type IrqKey = usize;

    /// Nothing that isn't done by `_start`, as exceptions can't wait for this to go to the right place.
    fn init() {}

    fn irq_lock() -> usize {
        // SAFETY: only clears the status register's IE.
        unsafe { hermes_mips_irq_lock() }
    }

    fn irq_unlock(key: usize) {
        if key != 0 {
            Self::irq_enable();
        }
    }

    fn irq_enable() {
        // SAFETY: only sets the status register's IE.
        unsafe { hermes_mips_irq_enable() };
    }

    fn init_context(stack_top: *mut u8, arg: usize) -> Context {
        let sp = (stack_top as usize & !15) - SWITCH_FRAME;
        let frame = sp as *mut usize;
        // SAFETY: the caller owns the stack, and the frame fits below its top.
        unsafe {
            frame.write_bytes(0, SWITCH_FRAME / size_of::<usize>());
            frame.add(0).write(__thread_start as *const () as usize);
            frame.add(1).write(arg);
        }
        Context { sp }
    }

    unsafe fn enter_user(_pc: usize, _arg: usize, _user_sp: usize, _kernel_sp: usize) -> ! {
        unreachable!("this port has no user mode: CONFIG_USERSPACE isn't set")
    }

    fn set_kernel_stack(_kernel_sp: usize) {}

    fn sync_icache(start: usize, size: usize) {
        // SAFETY: only affects caches, for addresses the caller says it's using.
        unsafe { hermes_mips_sync_icache(start, size) };
    }

    fn probe_privileged_operation() {
        // SAFETY: only reads a register, which is all there is to say about a port with no user mode.
        unsafe { hermes_mips_read_status() };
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
        unsafe { hermes_mips_idle_wait() };
    }

    fn cycle_count() -> u64 {
        count() as u64
    }

    fn exit(code: ExitCode) -> ! {
        let status = match code {
            ExitCode::Success => 0,
            ExitCode::Failure => 1,
        };
        // SAFETY: a semihosting call, for QEMU to end with this status.
        unsafe { hermes_mips_semihosting_exit(status) }
    }

    /// There's the one reset either way, so the two kinds are the same here.
    fn reset(_kind: ResetKind) -> ! {
        // SAFETY: the FPGA's register for this, which resets the board.
        unsafe { SOFTRES.write_volatile(SOFTRES_RESET) };
        loop {
            core::hint::spin_loop();
        }
    }

    /// As far as anything has one here. Malta's own is in its southbridge, behind PCI, with nothing
    /// else here to use that: this asks QEMU, which is the machine stopping.
    fn power_off() -> ! {
        Self::exit(ExitCode::Success)
    }

    fn probe_regs_survive_preemption(seed: usize, iterations: usize) -> bool {
        // SAFETY: saves and restores what the ABI says it must, and only then fills them.
        unsafe { hermes_mips_probe_preempt(seed, iterations) != 0 }
    }

    fn probe_clobber_caller_saved() {
        // SAFETY: only touches what a call may.
        unsafe { hermes_mips_probe_clobber() };
    }

    fn probe_regs_survive_switch(seed: usize, f: extern "C" fn()) -> bool {
        // SAFETY: as for the other probes, and `f` follows the C ABI.
        unsafe { hermes_mips_probe_switch(seed, f) != 0 }
    }
}

/// QEMU has no cache model for these, and neither has this: `CPU_HAS_DCACHE` isn't set, so maintenance does
/// nothing and every DMA buffer is taken to be coherent. A real Malta has caches, for a real port to see to.
// SAFETY: says it has none, by the trait's defaults.
unsafe impl Cache for Cpu {}
