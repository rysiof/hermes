//! RISC-V port: RV32 and RV64, machine mode, on QEMU `virt`.
#![no_std]

mod cache;

use core::arch::{asm, global_asm};
use hermes_arch_api::{Arch, Context, ExitCode, ResetKind, hermes_pick_switch, hermes_thread_main};

#[cfg(target_pointer_width = "64")]
macro_rules! xlen_asm {
    ($($body:tt)*) => {
        global_asm!(
            ".equ XLEN, 8",
            ".macro SX a, b",
            "sd \\a, \\b",
            ".endm",
            ".macro LX a, b",
            "ld \\a, \\b",
            ".endm",
            $($body)*
        );
    };
}

#[cfg(target_pointer_width = "32")]
macro_rules! xlen_asm {
    ($($body:tt)*) => {
        global_asm!(
            ".equ XLEN, 4",
            ".macro SX a, b",
            "sw \\a, \\b",
            ".endm",
            ".macro LX a, b",
            "lw \\a, \\b",
            ".endm",
            $($body)*
        );
    };
}

xlen_asm!(
    r#"
    .section .text.boot, "ax"
    .global _start
_start:
    csrw mie, zero
    csrw mstatus, zero
    # A machine can start every hart here, and the kernel uses one. This is the end of the others.
    csrr t0, mhartid
    li t1, {boot_hart}
    beq t0, t1, 6f
5:  wfi
    j 5b
6:
    # Zero says a trap came from the kernel, and is on the right stack already.
    csrw mscratch, zero
    .option push
    .option norelax
    la gp, __global_pointer$
    .option pop
    la sp, __stack_top

    # Copy .data from its load address, a no-op when ROM and RAM coincide.
    la t0, __data_start
    la t1, __data_end
    la t2, __data_load
1:  bgeu t0, t1, 2f
    lbu t3, 0(t2)
    sb t3, 0(t0)
    addi t0, t0, 1
    addi t2, t2, 1
    j 1b
2:
    # Clear .bss.
    la t0, __bss_start
    la t1, __bss_end
3:  bgeu t0, t1, 4f
    sb zero, 0(t0)
    addi t0, t0, 1
    j 3b
4:
    call hermes_boot
5:  wfi
    j 5b

    # Saved on the interrupted stack: every register a Rust handler may clobber, s0 to
    # remember that stack, the trap CSRs, and what may hold anything after user mode.
    .equ TRAP_REGS, 22
    .equ TRAP_FRAME, ((TRAP_REGS * XLEN + 15) / 16) * 16
    .equ SLOT_T0, 1 * XLEN
    .equ SLOT_A0, 8 * XLEN
    .equ SLOT_A1, 9 * XLEN
    .equ SLOT_A2, 10 * XLEN
    .equ SLOT_A3, 11 * XLEN
    .equ SLOT_A7, 15 * XLEN
    .equ SLOT_MEPC, 17 * XLEN
    .equ SLOT_MSTATUS, 18 * XLEN
    .equ SLOT_GP, 19 * XLEN
    .equ SLOT_TP, 20 * XLEN
    .equ SLOT_SP, 21 * XLEN
    .equ MSTATUS_MPP, 0x1800
    .equ CAUSE_USER_ECALL, 8

    .section .text.trap, "ax"
    .balign 4
    .global __trap_entry
__trap_entry:
    # mscratch holds the kernel stack in user mode and zero in the kernel.
    csrrw sp, mscratch, sp
    bnez sp, 1f
    csrrw sp, mscratch, sp
    addi sp, sp, -TRAP_FRAME
    SX t0, SLOT_T0(sp)
    addi t0, sp, TRAP_FRAME
    SX t0, SLOT_SP(sp)
    SX gp, SLOT_GP(sp)
    SX tp, SLOT_TP(sp)
    j 2f
1:
    addi sp, sp, -TRAP_FRAME
    SX t0, SLOT_T0(sp)
    csrr t0, mscratch
    SX t0, SLOT_SP(sp)
    csrw mscratch, zero
    SX gp, SLOT_GP(sp)
    SX tp, SLOT_TP(sp)
    .option push
    .option norelax
    la gp, __global_pointer$
    .option pop
2:
    SX ra, 0*XLEN(sp)
    SX t1, 2*XLEN(sp)
    SX t2, 3*XLEN(sp)
    SX t3, 4*XLEN(sp)
    SX t4, 5*XLEN(sp)
    SX t5, 6*XLEN(sp)
    SX t6, 7*XLEN(sp)
    SX a0, 8*XLEN(sp)
    SX a1, 9*XLEN(sp)
    SX a2, 10*XLEN(sp)
    SX a3, 11*XLEN(sp)
    SX a4, 12*XLEN(sp)
    SX a5, 13*XLEN(sp)
    SX a6, 14*XLEN(sp)
    SX a7, 15*XLEN(sp)
    SX s0, 16*XLEN(sp)
    csrr t0, mepc
    SX t0, SLOT_MEPC(sp)
    csrr t0, mstatus
    SX t0, SLOT_MSTATUS(sp)

    mv s0, sp
    csrr a0, mcause
    bltz a0, 5f

    li t1, MSTATUS_MPP
    and t1, t0, t1
    beqz t1, 3f

    # A synchronous exception in the kernel is always fatal.
    csrr a1, mepc
    la sp, __irq_stack_top
    call hermes_fatal
3:
    li t1, CAUSE_USER_ECALL
    beq a0, t1, 4f
    csrr a1, mtval
    call hermes_user_fault
    # It doesn't return here: this thread never runs again.
    unimp
4:
    # A system call runs like any kernel code, preemptible on the thread's kernel stack.
    LX t0, SLOT_MEPC(sp)
    addi t0, t0, 4
    SX t0, SLOT_MEPC(sp)
    csrsi mstatus, 8
    LX a0, SLOT_A7(sp)
    LX a1, SLOT_A0(s0)
    LX a2, SLOT_A1(s0)
    LX a3, SLOT_A2(s0)
    LX a4, SLOT_A3(s0)
    call hermes_syscall
    SX a0, SLOT_A0(s0)
    csrci mstatus, 8
    j 6f
5:
    la sp, __irq_stack_top
    slli a0, a0, 1
    srli a0, a0, 1
    call hermes_irq
    mv sp, s0
    call hermes_irq_exit
6:
    LX t0, SLOT_MEPC(sp)
    csrw mepc, t0
    LX t0, SLOT_MSTATUS(sp)
    csrw mstatus, t0
    li t1, MSTATUS_MPP
    and t0, t0, t1
    bnez t0, 7f
    addi t0, sp, TRAP_FRAME
    csrw mscratch, t0
7:
    LX gp, SLOT_GP(sp)
    LX tp, SLOT_TP(sp)
    LX ra, 0*XLEN(sp)
    LX t0, 1*XLEN(sp)
    LX t1, 2*XLEN(sp)
    LX t2, 3*XLEN(sp)
    LX t3, 4*XLEN(sp)
    LX t4, 5*XLEN(sp)
    LX t5, 6*XLEN(sp)
    LX t6, 7*XLEN(sp)
    LX a0, 8*XLEN(sp)
    LX a1, 9*XLEN(sp)
    LX a2, 10*XLEN(sp)
    LX a3, 11*XLEN(sp)
    LX a4, 12*XLEN(sp)
    LX a5, 13*XLEN(sp)
    LX a6, 14*XLEN(sp)
    LX a7, 15*XLEN(sp)
    LX s0, 16*XLEN(sp)
    LX sp, SLOT_SP(sp)
    mret

    # hermes_switch(from: *mut Context, to: *const Context)
    # Its own section, so images without threads can drop it.
    .section .text.switch, "ax"
    .equ SWITCH_REGS, 13
    .equ SWITCH_FRAME, ((SWITCH_REGS * XLEN + 15) / 16) * 16

    .global hermes_switch
hermes_switch:
    addi sp, sp, -SWITCH_FRAME
    SX ra, 0*XLEN(sp)
    SX s0, 1*XLEN(sp)
    SX s1, 2*XLEN(sp)
    SX s2, 3*XLEN(sp)
    SX s3, 4*XLEN(sp)
    SX s4, 5*XLEN(sp)
    SX s5, 6*XLEN(sp)
    SX s6, 7*XLEN(sp)
    SX s7, 8*XLEN(sp)
    SX s8, 9*XLEN(sp)
    SX s9, 10*XLEN(sp)
    SX s10, 11*XLEN(sp)
    SX s11, 12*XLEN(sp)
    SX sp, 0(a0)
    LX sp, 0(a1)
    LX ra, 0*XLEN(sp)
    LX s0, 1*XLEN(sp)
    LX s1, 2*XLEN(sp)
    LX s2, 3*XLEN(sp)
    LX s3, 4*XLEN(sp)
    LX s4, 5*XLEN(sp)
    LX s5, 6*XLEN(sp)
    LX s6, 7*XLEN(sp)
    LX s7, 8*XLEN(sp)
    LX s8, 9*XLEN(sp)
    LX s9, 10*XLEN(sp)
    LX s10, 11*XLEN(sp)
    LX s11, 12*XLEN(sp)
    addi sp, sp, SWITCH_FRAME
    ret

    # First run of a thread: s0 holds its argument.
    .global __thread_start
__thread_start:
    mv a0, s0
    csrsi mstatus, 8
    call {thread_main}
    "#,
    thread_main = sym hermes_thread_main,
    boot_hart = const hermes_config::RISCV_BOOT_HART,
);

unsafe extern "C" {
    fn __trap_entry();
    fn __thread_start();
    fn hermes_switch(from: *mut Context, to: *const Context);
}

const MSTATUS_MIE: usize = 1 << 3;

/// The test device on QEMU's `virt`.
#[cfg(not(CONFIG_RISCV_SEMIHOSTING_EXIT))]
mod board {
    use super::ExitCode;

    const SIFIVE_TEST: *mut u32 = 0x10_0000 as *mut u32;
    const SIFIVE_TEST_PASS: u32 = 0x5555;
    const SIFIVE_TEST_RESET: u32 = 0x7777;

    pub fn exit(code: ExitCode) {
        let value = match code {
            ExitCode::Success => SIFIVE_TEST_PASS,
            ExitCode::Failure => 0x3333 | (1 << 16),
        };
        // SAFETY: writing the finisher ends the machine.
        unsafe { SIFIVE_TEST.write_volatile(value) };
    }

    pub fn reset() {
        // SAFETY: writing this value resets the machine.
        unsafe { SIFIVE_TEST.write_volatile(SIFIVE_TEST_RESET) };
    }
}

/// A machine with no test device: asking QEMU to stop, and a pin that resets it.
#[cfg(CONFIG_RISCV_SEMIHOSTING_EXIT)]
mod board {
    use super::{ExitCode, asm};

    const SYS_EXIT: usize = 0x18;
    const ADP_STOPPED_APPLICATION_EXIT: usize = 0x20026;
    const ADP_STOPPED_RUN_TIME_ERROR: usize = 0x20023;
    const GPIO_OUTPUT_ENABLE: usize = hermes_dt::labels::restart_gpio::REG_ADDR + 0x08;
    const GPIO_OUTPUT_VALUE: usize = hermes_dt::labels::restart_gpio::REG_ADDR + 0x0c;
    /// Active low.
    const RESTART_PIN: u32 = 1 << 10;

    /// By the sequence QEMU looks for around `ebreak`, none of which may be compressed. RV32 only
    /// has a reason, which it maps to QEMU's exit status 0 or 1. RV64 has a block in memory, with the status in it.
    pub fn exit(code: ExitCode) {
        let (reason, status) = match code {
            ExitCode::Success => (ADP_STOPPED_APPLICATION_EXIT, 0),
            ExitCode::Failure => (ADP_STOPPED_RUN_TIME_ERROR, 1),
        };
        let block = [reason, status];
        #[cfg(target_pointer_width = "64")]
        let argument = block.as_ptr() as usize;
        #[cfg(target_pointer_width = "32")]
        let argument = block[0];
        // SAFETY: a semihosting call; the host reads `block` and stops the machine.
        unsafe {
            asm!(
                ".option push",
                ".option norvc",
                ".balign 16",
                "slli x0, x0, 0x1f",
                "ebreak",
                "srai x0, x0, 7",
                ".option pop",
                in("a0") SYS_EXIT,
                in("a1") argument,
            );
        }
    }

    pub fn reset() {
        // SAFETY: registers of the devicetree's node for this one thing, which resets the machine.
        unsafe {
            (GPIO_OUTPUT_VALUE as *mut u32).write_volatile(0);
            (GPIO_OUTPUT_ENABLE as *mut u32).write_volatile(RESTART_PIN);
        }
    }
}

const SWITCH_REGS: usize = 13;
const XLEN: usize = size_of::<usize>();
const SWITCH_FRAME: usize = (SWITCH_REGS * XLEN).next_multiple_of(16);

pub struct Cpu;

// SAFETY: the exit address is that of the QEMU `virt` machine, and the assembly
// above follows the contract described on each trait method.
unsafe impl Arch for Cpu {
    type IrqKey = usize;

    fn init() {
        // SAFETY: points traps at the handler above, which is 4-byte aligned, so
        // the low bits select direct mode.
        unsafe { asm!("csrw mtvec, {}", in(reg) __trap_entry as *const () as usize) };
    }

    fn irq_lock() -> usize {
        let previous: usize;
        // SAFETY: only clears MIE.
        unsafe { asm!("csrrci {}, mstatus, 8", out(reg) previous) };
        previous & MSTATUS_MIE
    }

    fn irq_unlock(key: usize) {
        if key != 0 {
            Self::irq_enable();
        }
    }

    fn irq_enable() {
        // SAFETY: only sets MIE.
        unsafe { asm!("csrsi mstatus, 8") };
    }

    fn init_context(stack_top: *mut u8, arg: usize) -> Context {
        let sp = (stack_top as usize & !15) - SWITCH_FRAME;
        let frame = sp as *mut usize;
        // SAFETY: the caller owns the stack, and the frame fits below its top.
        unsafe {
            frame.write_bytes(0, SWITCH_REGS);
            frame.add(0).write(__thread_start as *const () as usize);
            frame.add(1).write(arg);
        }
        Context { sp }
    }

    unsafe fn enter_user(pc: usize, arg: usize, user_sp: usize, kernel_sp: usize) -> ! {
        // SAFETY: mret goes to `pc` in user mode with interrupts on, per mstatus below, and
        // from there on traps use `kernel_sp`. Nothing of the kernel's stays in a register.
        unsafe {
            asm!(
                "csrci mstatus, 8",
                "csrw mepc, {pc}",
                "csrw mscratch, {kernel_sp}",
                "li t0, 0x1800",
                "csrc mstatus, t0",
                "li t0, 0x80",
                "csrs mstatus, t0",
                "mv sp, {user_sp}",
                "li ra, 0", "li gp, 0", "li tp, 0",
                "li t0, 0", "li t1, 0", "li t2, 0", "li t3, 0", "li t4, 0", "li t5, 0", "li t6, 0",
                "li s0, 0", "li s1, 0", "li s2, 0", "li s3, 0", "li s4, 0", "li s5, 0",
                "li s6, 0", "li s7, 0", "li s8, 0", "li s9, 0", "li s10, 0", "li s11, 0",
                "li a1, 0", "li a2, 0", "li a3, 0", "li a4, 0", "li a5, 0", "li a6, 0", "li a7, 0",
                "mret",
                pc = in(reg) pc,
                kernel_sp = in(reg) kernel_sp,
                user_sp = in(reg) user_sp,
                in("a0") arg,
                options(noreturn),
            )
        }
    }

    /// Nothing to do: the trap path set `mscratch` on the way out of this thread's last trap.
    fn set_kernel_stack(_kernel_sp: usize) {}

    /// All of it, as `fence.i` takes no range, which also waits for the data this hart wrote.
    fn sync_icache(_start: usize, _size: usize) {
        // SAFETY: only orders instruction fetches after earlier writes.
        unsafe { asm!("fence.i") };
    }

    fn probe_privileged_operation() {
        // SAFETY: only reads a register, or traps.
        unsafe { asm!("csrr {}, mstatus", out(reg) _) };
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
        // SAFETY: wfi wakes on a pending interrupt even with MIE clear, so one that
        // arrived before this point isn't lost.
        unsafe { asm!("wfi") };
    }

    fn cycle_count() -> u64 {
        let low: usize;
        // SAFETY: reads a counter. The upper half on RV32 isn't needed for deltas.
        unsafe { asm!("csrr {}, mcycle", out(reg) low) };
        low as u64
    }

    fn exit(code: ExitCode) -> ! {
        board::exit(code);
        loop {
            // SAFETY: wfi has no memory effects.
            unsafe { asm!("wfi") };
        }
    }

    /// There's the one reset either way, so the two kinds are the same here.
    fn reset(_kind: ResetKind) -> ! {
        board::reset();
        loop {
            // SAFETY: wfi has no memory effects.
            unsafe { asm!("wfi") };
        }
    }

    /// The only off switch there is, on either way of doing these: it stops the machine, and with
    /// QEMU, QEMU.
    fn power_off() -> ! {
        Self::exit(ExitCode::Success)
    }

    fn probe_regs_survive_preemption(seed: usize, iterations: usize) -> bool {
        let ok: usize;
        // SAFETY: saves and restores what it uses that the compiler can't be told
        // about (ra, s0), and declares the rest as clobbers. t5 and t6 hold the
        // counter and seed; a corrupted seed still fails the comparisons.
        unsafe {
            asm!(
                "addi sp, sp, -32",
                ".if {xlen} == 8",
                "sd ra, 0(sp)", "sd s0, 8(sp)", "sd gp, 16(sp)", "sd tp, 24(sp)",
                ".else",
                "sw ra, 0(sp)", "sw s0, 4(sp)", "sw gp, 8(sp)", "sw tp, 12(sp)",
                ".endif",
                "addi gp, t6, 28",
                "addi tp, t6, 29",
                "addi ra, t6, 1",
                "addi t0, t6, 2",
                "addi t1, t6, 3",
                "addi t2, t6, 4",
                "addi t3, t6, 5",
                "addi t4, t6, 6",
                "addi a1, t6, 9",
                "addi a2, t6, 10",
                "addi a3, t6, 11",
                "addi a4, t6, 12",
                "addi a5, t6, 13",
                "addi a6, t6, 14",
                "addi a7, t6, 15",
                "addi s0, t6, 16",
                "addi s2, t6, 18",
                "addi s3, t6, 19",
                "addi s4, t6, 20",
                "addi s5, t6, 21",
                "addi s6, t6, 22",
                "addi s7, t6, 23",
                "addi s8, t6, 24",
                "addi s9, t6, 25",
                "addi s10, t6, 26",
                "addi s11, t6, 27",
                "2:",
                "addi a0, ra, -1", "bne a0, t6, 3f",
                "addi a0, t0, -2", "bne a0, t6, 3f",
                "addi a0, t1, -3", "bne a0, t6, 3f",
                "addi a0, t2, -4", "bne a0, t6, 3f",
                "addi a0, t3, -5", "bne a0, t6, 3f",
                "addi a0, t4, -6", "bne a0, t6, 3f",
                "addi a0, a1, -9", "bne a0, t6, 3f",
                "addi a0, a2, -10", "bne a0, t6, 3f",
                "addi a0, a3, -11", "bne a0, t6, 3f",
                "addi a0, a4, -12", "bne a0, t6, 3f",
                "addi a0, a5, -13", "bne a0, t6, 3f",
                "addi a0, a6, -14", "bne a0, t6, 3f",
                "addi a0, a7, -15", "bne a0, t6, 3f",
                "addi a0, s0, -16", "bne a0, t6, 3f",
                "addi a0, s2, -18", "bne a0, t6, 3f",
                "addi a0, s3, -19", "bne a0, t6, 3f",
                "addi a0, s4, -20", "bne a0, t6, 3f",
                "addi a0, s5, -21", "bne a0, t6, 3f",
                "addi a0, s6, -22", "bne a0, t6, 3f",
                "addi a0, s7, -23", "bne a0, t6, 3f",
                "addi a0, s8, -24", "bne a0, t6, 3f",
                "addi a0, s9, -25", "bne a0, t6, 3f",
                "addi a0, s10, -26", "bne a0, t6, 3f",
                "addi a0, s11, -27", "bne a0, t6, 3f",
                "addi a0, gp, -28", "bne a0, t6, 3f",
                "addi a0, tp, -29", "bne a0, t6, 3f",
                "addi t5, t5, -1",
                "bnez t5, 2b",
                "li a0, 1",
                "j 4f",
                "3:",
                "li a0, 0",
                "4:",
                ".if {xlen} == 8",
                "ld ra, 0(sp)", "ld s0, 8(sp)", "ld gp, 16(sp)", "ld tp, 24(sp)",
                ".else",
                "lw ra, 0(sp)", "lw s0, 4(sp)", "lw gp, 8(sp)", "lw tp, 12(sp)",
                ".endif",
                "addi sp, sp, 32",
                xlen = const XLEN,
                inout("t6") seed => _,
                inout("t5") iterations => _,
                out("a0") ok,
                out("a1") _, out("a2") _, out("a3") _, out("a4") _, out("a5") _, out("a6") _, out("a7") _,
                out("t0") _, out("t1") _, out("t2") _, out("t3") _, out("t4") _,
                out("s2") _, out("s3") _, out("s4") _, out("s5") _, out("s6") _, out("s7") _,
                out("s8") _, out("s9") _, out("s10") _, out("s11") _,
            );
        }
        ok != 0
    }

    fn probe_clobber_caller_saved() {
        // SAFETY: every register written is declared as clobbered.
        unsafe {
            asm!(
                "li ra, -1",
                "li t0, -1",
                "li t1, -1",
                "li t2, -1",
                "li t3, -1",
                "li t4, -1",
                "li t5, -1",
                "li t6, -1",
                "li a0, -1",
                "li a1, -1",
                "li a2, -1",
                "li a3, -1",
                "li a4, -1",
                "li a5, -1",
                "li a6, -1",
                "li a7, -1",
                out("ra") _, out("t0") _, out("t1") _, out("t2") _, out("t3") _, out("t4") _, out("t5") _, out("t6") _, out("a0") _, out("a1") _, out("a2") _, out("a3") _, out("a4") _, out("a5") _, out("a6") _, out("a7") _,
            );
        }
    }

    fn probe_regs_survive_switch(seed: usize, f: extern "C" fn()) -> bool {
        let ok: usize;
        // SAFETY: as in probe_regs_survive_preemption; `f` follows the C ABI, so it
        // must preserve exactly what this checks. ra is clobbered by the call.
        unsafe {
            asm!(
                "addi sp, sp, -16",
                ".if {xlen} == 8",
                "sd s0, 0(sp)", "sd s1, 8(sp)",
                ".else",
                "sw s0, 0(sp)", "sw s1, 4(sp)",
                ".endif",
                "mv s0, a1",
                "addi s1, s0, 1",
                "addi s2, s0, 2",
                "addi s3, s0, 3",
                "addi s4, s0, 4",
                "addi s5, s0, 5",
                "addi s6, s0, 6",
                "addi s7, s0, 7",
                "addi s8, s0, 8",
                "addi s9, s0, 9",
                "addi s10, s0, 10",
                "addi s11, s0, 11",
                "jalr a2",
                "li a0, 0",
                "addi t0, s1, -1", "bne t0, s0, 3f",
                "addi t0, s2, -2", "bne t0, s0, 3f",
                "addi t0, s3, -3", "bne t0, s0, 3f",
                "addi t0, s4, -4", "bne t0, s0, 3f",
                "addi t0, s5, -5", "bne t0, s0, 3f",
                "addi t0, s6, -6", "bne t0, s0, 3f",
                "addi t0, s7, -7", "bne t0, s0, 3f",
                "addi t0, s8, -8", "bne t0, s0, 3f",
                "addi t0, s9, -9", "bne t0, s0, 3f",
                "addi t0, s10, -10", "bne t0, s0, 3f",
                "addi t0, s11, -11", "bne t0, s0, 3f",
                "li a0, 1",
                "3:",
                ".if {xlen} == 8",
                "ld s0, 0(sp)", "ld s1, 8(sp)",
                ".else",
                "lw s0, 0(sp)", "lw s1, 4(sp)",
                ".endif",
                "addi sp, sp, 16",
                xlen = const XLEN,
                inout("a1") seed => _,
                inout("a2") f => _,
                out("a0") ok,
                out("ra") _,
                out("a3") _, out("a4") _, out("a5") _, out("a6") _, out("a7") _,
                out("t0") _, out("t1") _, out("t2") _, out("t3") _, out("t4") _, out("t5") _, out("t6") _,
                out("s2") _, out("s3") _, out("s4") _, out("s5") _, out("s6") _, out("s7") _,
                out("s8") _, out("s9") _, out("s10") _, out("s11") _,
            );
        }
        ok != 0
    }
}
