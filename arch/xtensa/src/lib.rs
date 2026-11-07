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

/// Zephyr's `semihost_exec`, with Arm's calls and Arm's answers, made of the simulator's own:
/// `simcall`, which is what QEMU's `-semihosting` answers on Xtensa. Its calls are POSIX's, by
/// number in a2 and arguments in a3 to a5, and QEMU passes `open`'s flags to the host's `open`
/// unchanged, so they're Linux's here. A call Arm has and this can't make answers -1.
///
/// # Safety
///
/// `args` is the block `op` reads, and whatever it names the host may write: a buffer for a read.
#[cfg(CONFIG_SEMIHOST)]
pub unsafe fn semihost_exec(op: usize, args: *mut usize) -> isize {
    const SYS_READ: usize = 3;
    const SYS_OPEN: usize = 5;
    const SYS_CLOSE: usize = 6;
    const SYS_LSEEK: usize = 19;
    const STDIN: usize = 0;
    const SEEK_SET: usize = 0;
    const SEEK_CUR: usize = 1;
    const SEEK_END: usize = 2;
    // QEMU hands `open` its flags as they are, so they're the host's: Linux's.
    const O_WRONLY: usize = 0x1;
    const O_RDWR: usize = 0x2;
    const O_CREAT: usize = 0x40;
    const O_TRUNC: usize = 0x200;
    const O_APPEND: usize = 0x400;
    // SAFETY: the caller's: `args` has as many words as `op` reads.
    let arg = |i: usize| unsafe { args.add(i).read() };
    // SAFETY: each call is the simulator's, on memory the caller has handed over for it.
    let call = |what, a, b, c| unsafe { hermes_xtensa_simcall(what, a, b, c) } as isize;
    match op {
        // SYS_OPEN: Arm's modes, r, r+, w, w+, a and a+, each with and without b, as POSIX's flags.
        0x01 => {
            // SAFETY: the name is `arg(2)` bytes long, as the caller says.
            let name = unsafe { core::slice::from_raw_parts(arg(0) as *const u8, arg(2)) };
            let mode = arg(1);
            if name == b":tt" {
                return if mode < 4 { STDIN as isize } else { STDOUT as isize };
            }
            let access = match mode >> 1 {
                0 => 0,
                1 => O_RDWR,
                2 => O_WRONLY | O_CREAT | O_TRUNC,
                3 => O_RDWR | O_CREAT | O_TRUNC,
                4 => O_WRONLY | O_CREAT | O_APPEND,
                5 => O_RDWR | O_CREAT | O_APPEND,
                _ => return -1,
            };
            call(SYS_OPEN, arg(0), access, 0o644)
        }
        0x02 => call(SYS_CLOSE, arg(0), 0, 0).min(0),
        // SYS_WRITEC and SYS_WRITE0: a character, or a string up to its NUL.
        0x03 => call(SYS_WRITE, STDOUT, args as usize, 1).min(0),
        0x04 => {
            // SAFETY: the caller's string ends in a NUL.
            let length = unsafe { core::ffi::CStr::from_ptr(args as *const core::ffi::c_char) }.count_bytes();
            call(SYS_WRITE, STDOUT, args as usize, length).min(0)
        }
        // SYS_WRITE and SYS_READ answer what's left over, not what was done.
        0x05 | 0x06 => {
            let what = if op == 0x05 { SYS_WRITE } else { SYS_READ };
            let done = call(what, arg(0), arg(1), arg(2));
            if done < 0 { -1 } else { arg(2) as isize - done }
        }
        // SYS_READC.
        0x07 => {
            let mut byte = 0u8;
            if call(SYS_READ, STDIN, &raw mut byte as usize, 1) == 1 {
                byte as isize
            } else {
                -1
            }
        }
        // SYS_SEEK, to an offset from the start.
        0x0a => call(SYS_LSEEK, arg(0), arg(1), SEEK_SET).min(0),
        // SYS_FLEN, by seeking to the end and back.
        0x0c => {
            let here = call(SYS_LSEEK, arg(0), 0, SEEK_CUR);
            if here < 0 {
                return -1;
            }
            let length = call(SYS_LSEEK, arg(0), 0, SEEK_END);
            call(SYS_LSEEK, arg(0), here as usize, SEEK_SET);
            length
        }
        _ => -1,
    }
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

    fn coredump_target() -> u16 {
        // Zephyr's COREDUMP_TGT_XTENSA.
        5
    }

    #[cfg(CONFIG_DEBUG_COREDUMP)]
    fn coredump_registers(out: &mut [u8]) -> Option<(u16, usize)> {
        coredump::registers(out)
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

/// Registers as a fatal exception found them. `__exception` saves every one of them in its frame on the
/// stack that was in use, before it knows whether it's an interrupt, and on its way to a fatal error
/// says where that is, with EXCCAUSE and EXCVADDR, which aren't in it. That's all Zephyr's block has.
#[cfg(CONFIG_DEBUG_COREDUMP)]
mod coredump {
    unsafe extern "C" {
        /// The frame's address, EXCCAUSE and EXCVADDR: in `port.s`, as it's written there. The address
        /// is non-zero once a fatal exception has written them.
        static hermes_xtensa_fault: [u32; 3];
    }

    // Where `__exception` keeps each register in its frame, as `port.s`'s F_ offsets have it.
    const F_A0: usize = 0;
    const F_A2: usize = 4;
    const F_SP: usize = 60;
    const F_SAR: usize = 64;
    const F_EPC: usize = 68;
    const F_PS: usize = 72;
    const F_SCOMPARE1: usize = 76;
    const F_LBEG: usize = 80;
    const F_LEND: usize = 84;
    const F_LCOUNT: usize = 88;

    /// Zephyr's `enum xtensa_soc_code`: XTENSA_SOC_DC233C.
    const SOC_DC233C: u8 = 6;
    /// Zephyr's XTENSA_BLOCK_HDR_VER, of the block's own header.
    const BLOCK_VERSION: u16 = 2;
    /// Zephyr's XTENSA_TOOLCHAIN_VARIANT, which is 0 for a toolchain other than the Zephyr SDK's GCC
    /// or Cadence's XCC, as LLVM is. Only Intel's ADSP has registers numbered by toolchain.
    const TOOLCHAIN_OTHER: u8 = 0;
    /// The registers: PC, EXCCAUSE, EXCVADDR, SAR, PS, SCOMPARE1, a0 to a15, LBEG, LEND and LCOUNT,
    /// as Zephyr has them for a core with S32C1I and loops, as the dc233c is.
    const REGISTERS: usize = 25;
    const LENGTH: usize = 4 + REGISTERS * 4;

    /// Zephyr's Xtensa architecture block, version 1, with block header version 2.
    pub fn registers(out: &mut [u8]) -> Option<(u16, usize)> {
        // SAFETY: written only on the way to a fatal error, which doesn't return, and read by that
        // error's handling.
        let [frame, exccause, excvaddr] = unsafe { core::ptr::read_volatile(&raw const hermes_xtensa_fault) };
        if frame == 0 {
            return None;
        }
        let frame = frame as usize;
        // SAFETY: the frame `__exception` wrote, on a stack nothing has run on since.
        let word = |offset: usize| unsafe { ((frame + offset) as *const u32).read_volatile() };
        let out = out.get_mut(..LENGTH)?;
        out[0] = SOC_DC233C;
        out[1..3].copy_from_slice(&BLOCK_VERSION.to_le_bytes());
        out[3] = TOOLCHAIN_OTHER;
        let mut registers = [0u32; REGISTERS];
        registers[0] = word(F_EPC);
        registers[1] = exccause;
        registers[2] = excvaddr;
        registers[3] = word(F_SAR);
        registers[4] = word(F_PS);
        registers[5] = word(F_SCOMPARE1);
        registers[6] = word(F_A0);
        registers[7] = word(F_SP);
        // a2 to a15 are one after the other.
        for (index, register) in registers[8..22].iter_mut().enumerate() {
            *register = word(F_A2 + index * 4);
        }
        registers[22] = word(F_LBEG);
        registers[23] = word(F_LEND);
        registers[24] = word(F_LCOUNT);
        for (register, chunk) in registers.iter().zip(out[4..].chunks_mut(4)) {
            chunk.copy_from_slice(&register.to_le_bytes());
        }
        Some((1, LENGTH))
    }
}
