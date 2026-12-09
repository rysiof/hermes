//! RISC-V port: RV32 and RV64, on QEMU `virt`. The kernel runs in machine mode, or with
//! `CONFIG_RISCV_S_MODE` in supervisor mode, on the shim at the bottom of this file.
//!
//! The two are one trap path, with the CSRs and bits that differ named by constants. What's different
//! in supervisor mode is that it can't run code user mode can reach, not ever. So a trap from user
//! mode arrives on user mode's map, in code in pages of their own that map shows only to the kernel,
//! and goes straight to the kernel's map, and back on the way out: see `CONFIG_RISCV_S_MODE` in §7.23.
//!
//! With `CONFIG_FPU`, on a target with F, each thread's f0 to f31 and fcsr are its own, kept as its
//! integer registers are: those a call may change in the trap frame, and those it has to keep at a
//! switch. `status.FS` says whether a trap has to save any: only if they've been written since the
//! last time something saved them, or the trap is from user mode. See `docs/DESIGN.md` §7.55.
#![no_std]

// RISCV_ISA_RV64I and FPU say what the Rust target does, which Kconfig can't choose: they have to agree.
#[cfg(all(target_pointer_width = "64", not(CONFIG_RISCV_ISA_RV64I)))]
compile_error!("an RV64 Rust target: the board's defconfig needs CONFIG_RISCV_ISA_RV64I=y");
#[cfg(all(target_pointer_width = "32", CONFIG_RISCV_ISA_RV64I))]
compile_error!("CONFIG_RISCV_ISA_RV64I=y, but the Rust target is RV32");
// Stable Rust leaves F and D out of its cfg, so the build says which target this is, as riscv_hard_float:
// riscv64gc, with both, and the lp64d ABI.
#[cfg(all(any(riscv_hard_float, target_feature = "f"), not(CONFIG_FPU)))]
compile_error!("the Rust target has F: the board's defconfig needs CONFIG_FPU=y");
#[cfg(all(not(any(riscv_hard_float, target_feature = "f")), CONFIG_FPU))]
compile_error!("CONFIG_FPU=y, but the Rust target has no F: riscv64gc is the target with it");
#[cfg(all(
    any(riscv_hard_float, target_feature = "d"),
    not(CONFIG_CPU_HAS_FPU_DOUBLE_PRECISION)
))]
compile_error!("the Rust target has D: the board's defconfig needs CONFIG_RISCV_ISA_EXT_D=y");
#[cfg(all(
    not(any(riscv_hard_float, target_feature = "d")),
    CONFIG_CPU_HAS_FPU_DOUBLE_PRECISION
))]
compile_error!("CONFIG_RISCV_ISA_EXT_D=y, but the Rust target has no D");
#[cfg(all(CONFIG_SMP, CONFIG_RISCV_S_MODE_EXTERNAL_SBI, CONFIG_USERSPACE))]
compile_error!(
    "user mode with SMP under the firmware: tp is the hart's number, and a trap from user mode would find the user's"
);
#[cfg(all(CONFIG_FPU, CONFIG_RISCV_ISA_EXT_H))]
compile_error!("CONFIG_FPU=y with the hypervisor extension: guests' FP registers aren't kept apart from the host's");

mod cache;
#[cfg(CONFIG_RISCV_ISA_EXT_H)]
pub mod hyp;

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
            fp_macros!(),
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
            fp_macros!(),
            $($body)*
        );
    };
}

/// Floating point registers' width, and loads and stores of them, FSX and FLX, with FZERO to clear
/// one and FS_SET to set `status.FS`. Nothing in them is used without `HERMES_FPU`.
#[cfg(CONFIG_CPU_HAS_FPU_DOUBLE_PRECISION)]
macro_rules! fp_macros {
    () => {
        concat!(
            ".equ FLEN, 8\n",
            ".macro FSX a, b\n fsd \\a, \\b\n.endm\n",
            ".macro FLX a, b\n fld \\a, \\b\n.endm\n",
            ".macro FZERO a\n fcvt.d.w \\a, zero\n.endm\n",
            fs_set_macro!(),
        )
    };
}
#[cfg(not(CONFIG_CPU_HAS_FPU_DOUBLE_PRECISION))]
macro_rules! fp_macros {
    () => {
        concat!(
            ".equ FLEN, 4\n",
            ".macro FSX a, b\n fsw \\a, \\b\n.endm\n",
            ".macro FLX a, b\n flw \\a, \\b\n.endm\n",
            ".macro FZERO a\n fcvt.s.w \\a, zero\n.endm\n",
            fs_set_macro!(),
        )
    };
}
/// `status.FS` to `state`, by way of t0: 1 Initial, 2 Clean, 3 Dirty.
macro_rules! fs_set_macro {
    () => {
        concat!(
            ".macro FS_SET csr, state\n",
            " li t0, 3 << 13\n csrc \\csr, t0\n",
            " li t0, \\state << 13\n csrs \\csr, t0\n",
            ".endm\n",
        )
    };
}

#[cfg(not(CONFIG_RISCV_S_MODE))]
mod csr {
    pub const STATUS: usize = 0x300;
    pub const SCRATCH: usize = 0x340;
    pub const EPC: usize = 0x341;
    pub const CAUSE: usize = 0x342;
    pub const TVAL: usize = 0x343;
    /// The bit for interrupts being on, and the one for the mode a trap came from, in `STATUS`.
    pub const STATUS_IE: usize = 8;
    pub const STATUS_PP: usize = 0x1800;
    pub const CYCLE: usize = 0xb00;
}

#[cfg(CONFIG_RISCV_S_MODE)]
mod csr {
    pub const STATUS: usize = 0x100;
    pub const SCRATCH: usize = 0x140;
    pub const EPC: usize = 0x141;
    pub const CAUSE: usize = 0x142;
    pub const TVAL: usize = 0x143;
    pub const STATUS_IE: usize = 2;
    pub const STATUS_PP: usize = 0x100;
    pub const CYCLE: usize = 0xc00;
}

xlen_asm!(
    r#"
    .equ HERMES_S_MODE, {s_mode}
    # Under firmware, with SBI to ask: RISCV_S_MODE_EXTERNAL_SBI. With SMP, tp is then the hart's number.
    .equ HERMES_SBI, {sbi}
    .equ HERMES_TP_CPU, {sbi} && {smp}
    .equ SBI_EXT_HSM, 0x48534d
    .equ SBI_EXT_DBCN, 0x4442434e
    .equ SUPERVISOR_SUM, 1 << 18
    # RV32E has no registers from x16 up, and ilp32e's a0 to a5 are all that it passes in registers.
    .equ HERMES_RV32E, {rv32e}
    .equ HERMES_MM, {mm}
    .equ HERMES_PMP_GUARD, {pmp_guard}
    .equ HERMES_PAGING, {paging}
    .equ HERMES_COREDUMP, {coredump}
    .equ STATUS_IE, {status_ie}
    .equ HERMES_SMP, {smp}
    .equ HERMES_NESTED, {nested}
    .equ HERMES_FPU, {fpu}
    .equ FS_INITIAL, 1
    .equ FS_CLEAN, 2
    .equ HERMES_CPUS, {cpus}
    .equ ISR_STACK_SIZE, {isr_stack_size}
    .equ CLINT_MSIP, {clint}

    # Every floating point register and fcsr cleared, as a new thread or user mode is to find them.
    .macro FP_ZERO_ALL
    .irp r, f0,f1,f2,f3,f4,f5,f6,f7,f8,f9,f10,f11,f12,f13,f14,f15,f16,f17,f18,f19,f20,f21,f22,f23,f24,f25,f26,f27,f28,f29,f30,f31
    FZERO \r
    .endr
    fscsr zero
    .endm

    # Those a call may change, ft0 to ft11 and fa0 to fa7, and fcsr, which a trap frame keeps. op is
    # FSX or FLX, and t1 goes through fcsr.
    .macro FP_CALLER_SAVED op, base
    \op f0, FP_TRAP + 0*FLEN(\base)
    \op f1, FP_TRAP + 1*FLEN(\base)
    \op f2, FP_TRAP + 2*FLEN(\base)
    \op f3, FP_TRAP + 3*FLEN(\base)
    \op f4, FP_TRAP + 4*FLEN(\base)
    \op f5, FP_TRAP + 5*FLEN(\base)
    \op f6, FP_TRAP + 6*FLEN(\base)
    \op f7, FP_TRAP + 7*FLEN(\base)
    \op f10, FP_TRAP + 8*FLEN(\base)
    \op f11, FP_TRAP + 9*FLEN(\base)
    \op f12, FP_TRAP + 10*FLEN(\base)
    \op f13, FP_TRAP + 11*FLEN(\base)
    \op f14, FP_TRAP + 12*FLEN(\base)
    \op f15, FP_TRAP + 13*FLEN(\base)
    \op f16, FP_TRAP + 14*FLEN(\base)
    \op f17, FP_TRAP + 15*FLEN(\base)
    \op f28, FP_TRAP + 16*FLEN(\base)
    \op f29, FP_TRAP + 17*FLEN(\base)
    \op f30, FP_TRAP + 18*FLEN(\base)
    \op f31, FP_TRAP + 19*FLEN(\base)
    .endm

    # Those a call has to keep, fs0 to fs11, which a switch frame keeps.
    .macro FP_CALLEE_SAVED op, base
    \op f8, FP_SWITCH + 0*FLEN(\base)
    \op f9, FP_SWITCH + 1*FLEN(\base)
    \op f18, FP_SWITCH + 2*FLEN(\base)
    \op f19, FP_SWITCH + 3*FLEN(\base)
    \op f20, FP_SWITCH + 4*FLEN(\base)
    \op f21, FP_SWITCH + 5*FLEN(\base)
    \op f22, FP_SWITCH + 6*FLEN(\base)
    \op f23, FP_SWITCH + 7*FLEN(\base)
    \op f24, FP_SWITCH + 8*FLEN(\base)
    \op f25, FP_SWITCH + 9*FLEN(\base)
    \op f26, FP_SWITCH + 10*FLEN(\base)
    \op f27, FP_SWITCH + 11*FLEN(\base)
    .endm

    # Whether a trap whose status is in \reg has the floating point registers in its frame, as a
    # branch to \label if not. They're there if they'd been written since they were last saved, which
    # status.SD says, as FS being Dirty: otherwise all of what's in them that anyone needs is kept
    # elsewhere already, by an outer trap's frame or by being what a call keeps. And from user mode
    # always, as it's to see only its own. Changes t1.
    .macro FP_IF_IN_FRAME reg, label
    bltz \reg, 1001f
    li t1, MSTATUS_MPP
    and t1, \reg, t1
    bnez t1, \label
1001:
    .endm

    # Sets sp to the top of this hart's interrupt stack. Changes t0 and t1.
    # Copies a word of the trap frame at s0 into the core dump's registers at t1: frame slot, then register.
    .macro FAULT_COPY slot, register
    LX t0, \slot*XLEN(s0)
    SX t0, \register*XLEN(t1)
    .endm

    .macro IRQ_STACK_TOP
    .if HERMES_SMP
    .if HERMES_TP_CPU
    mv t0, tp
    .else
    csrr t0, mhartid
    .endif
    addi t0, t0, 1
    li t1, ISR_STACK_SIZE
    mul t0, t0, t1
    la sp, __smp_irq_stacks
    add sp, sp, t0
    .else
    la sp, __irq_stack_top
    .endif
    .endm

    .macro TRAP_RETURN
    .if HERMES_S_MODE
    sret
    .else
    mret
    .endif
    .endm

    .section .text.boot, "ax"
    .global _start
_start:
    .if HERMES_SBI
    # Started in supervisor mode by the firmware, with this hart's number in a0. The firmware picks
    # whichever hart it likes to start here, and the kernel boots on its own: if this isn't that one,
    # HSM starts that one here, and stops this, until the kernel asks for it by HSM too.
    csrw sie, zero
    li t0, SUPERVISOR_SUM
    csrw sstatus, t0
    li t1, {boot_hart}
    beq a0, t1, 1f
    mv a0, t1
    la a1, _start
    li a2, 0
    li a6, 0
    li a7, SBI_EXT_HSM
    ecall
    bnez a0, 3f
    li a6, 1
    li a7, SBI_EXT_HSM
    ecall
5:  wfi
    j 5b
    # Hart 0 wouldn't start: nothing will boot, so it's said, byte by byte on the firmware's debug console,
    # before this stops here for good. The image's own console isn't set up, and isn't this hart's.
3:  la t2, __sbi_no_boot_hart
4:  lbu a0, 0(t2)
    beqz a0, 5b
    li a6, 2
    li a7, SBI_EXT_DBCN
    ecall
    addi t2, t2, 1
    j 4b
1:
    # Its number, which the kernel keeps in tp, as supervisor mode can't read mhartid.
    mv tp, zero
    .else
    csrw mie, zero
    csrw mstatus, zero
    .endif
    .if HERMES_FPU
    # On, from the first instruction of Rust, which may use it anywhere, and with nothing in it.
    FS_SET {status}, FS_INITIAL
    FP_ZERO_ALL
    FS_SET {status}, FS_INITIAL
    .endif
    .if !HERMES_SBI
    # A machine can start every hart here, and the kernel uses one. This is the end of the others.
    csrr t0, mhartid
    li t1, {boot_hart}
    beq t0, t1, 6f
    .if HERMES_SMP
    # With several CPUs this is where the others wait to be told, by this hart's software interrupt,
    # which ends a wfi though the trap isn't taken. What's looked at isn't in .bss, which the first
    # hart is about to clear. Harts past what's been configured stay here for good.
    li t1, HERMES_CPUS
    bgeu t0, t1, 5f
    .option push
    .option norelax
    la gp, __global_pointer$
    .option pop
    li t1, 1 << 3
    csrw mie, t1
    la t2, __riscv_hart_stacks
    slli t1, t0, (XLEN / 4) + 1
    add t2, t2, t1
7:  wfi
    LX sp, 0(t2)
    beqz sp, 7b
    csrw mie, zero
    li t1, CLINT_MSIP
    slli t0, t0, 2
    add t1, t1, t0
    sw zero, 0(t1)
    csrw {scratch}, zero
    call hermes_secondary_main
    .endif
5:  wfi
    j 5b
    .endif
6:
    .if HERMES_S_MODE && !HERMES_SBI
    j __shim_start
    .global __s_start
__s_start:
    .endif
    # Zero says a trap came from the kernel, and is on the right stack already.
    csrw {scratch}, zero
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
    lbu a0, 0(t2)
    sb a0, 0(t0)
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

    .if HERMES_SBI
    .section .rodata.boot, "a"
__sbi_no_boot_hart:
    .asciz "hermes: HSM won't start hart 0, which the kernel boots on\n"
    .section .text.boot, "ax"
    .endif

    .if HERMES_SBI && HERMES_SMP
    # Where HSM starts each other hart, in supervisor mode with translation off, with its number in a0
    # and what `Cpu::start_cpu` gave it in a1, which is its stack. Its number stays in tp from now on.
    .global __sbi_secondary_start
__sbi_secondary_start:
    csrw sie, zero
    li t0, SUPERVISOR_SUM
    csrw sstatus, t0
    mv tp, a0
    mv sp, a1
    .option push
    .option norelax
    la gp, __global_pointer$
    .option pop
    csrw {scratch}, zero
    call hermes_secondary_main
    .endif

    # Saved on the interrupted stack: every register a Rust handler may clobber, s0 to
    # remember that stack, the trap CSRs, and what may hold anything after user mode.
    .equ TRAP_REGS, 22
    # The floating point registers after the rest: 20 of them, then fcsr in a word of its own.
    .equ FP_TRAP, ((TRAP_REGS * XLEN + 7) / 8) * 8
    .equ FP_TRAP_FCSR, FP_TRAP + 20 * FLEN
    .equ FP_TRAP_SIZE, HERMES_FPU * (20 * FLEN + 8)
    .equ TRAP_FRAME, ((FP_TRAP + FP_TRAP_SIZE + 15) / 16) * 16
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
    .equ MSTATUS_MPP, {status_pp}
    .equ CAUSE_USER_ECALL, 8
    .equ CAUSE_INSTRUCTION_PAGE_FAULT, 12
    .equ CAUSE_LOAD_PAGE_FAULT, 13
    .equ CAUSE_STORE_PAGE_FAULT, 15

    .if HERMES_S_MODE
    .section .text.trap_page, "ax"
    .balign 4096
    .global __trap_page_start
__trap_page_start:
    .else
    .section .text.trap, "ax"
    .balign 4
    .endif
    .global __trap_entry
__trap_entry:
    # mscratch holds the kernel stack in user mode and zero in the kernel.
    csrrw sp, {scratch}, sp
    bnez sp, 1f
    csrrw sp, {scratch}, sp
    .if HERMES_MM
    # Whether the fault is what the stack pointer has hit, on a guard page, or is about to. There's
    # nowhere to save anything if so, so all there is to do is stop. Only what's in the middle of
    # going to the kernel's map has anything in the scratch register, and that isn't this.
    csrw {scratch}, t0
    csrr t0, {cause}
    bltz t0, 8f
    csrr t0, {tval}
    xor t0, t0, sp
    srli t0, t0, 12
    bnez t0, 8f
    csrrw t0, {scratch}, zero
    csrr a0, {cause}
    csrr a1, {epc}
    IRQ_STACK_TOP
    call hermes_fatal
8:  csrrw t0, {scratch}, zero
    .endif
    .if HERMES_PMP_GUARD
    # A load or store access fault by a thread under the stack guard, mstatus.MPRV, near its stack
    # pointer, is the guard's: the stack it came on is what's at fault, so nothing is saved on it,
    # and it's straight to the interrupt stack. Anything else, a bus error included, is as before.
    csrw {scratch}, t0
    csrr t0, {status}
    srli t0, t0, 17
    andi t0, t0, 1
    beqz t0, 8f
    csrr t0, {cause}
    addi t0, t0, -5
    beqz t0, 9f
    addi t0, t0, -2
    bnez t0, 8f
9:  csrr t0, {tval}
    sub t0, sp, t0
    addi t0, t0, 2047
    addi t0, t0, 2047
    srli t0, t0, 13
    bnez t0, 8f
    csrrw t0, {scratch}, zero
    csrr a0, {cause}
    csrr a1, {epc}
    IRQ_STACK_TOP
    call hermes_fatal
8:  csrrw t0, {scratch}, zero
    .endif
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
    csrr t0, {scratch}
    SX t0, SLOT_SP(sp)
    csrw {scratch}, zero
    SX gp, SLOT_GP(sp)
    SX tp, SLOT_TP(sp)
    .option push
    .option norelax
    la gp, __global_pointer$
    .option pop
    .if HERMES_S_MODE
    # The rest of the kernel's only on the kernel's own map.
    la t0, __riscv_kernel_satp
    LX t0, 0(t0)
    csrw satp, t0
    sfence.vma
    .endif
2:
    SX ra, 0*XLEN(sp)
    SX t1, 2*XLEN(sp)
    SX t2, 3*XLEN(sp)
    .if !HERMES_RV32E
    SX t3, 4*XLEN(sp)
    SX t4, 5*XLEN(sp)
    SX t5, 6*XLEN(sp)
    SX t6, 7*XLEN(sp)
    SX a6, 14*XLEN(sp)
    SX a7, 15*XLEN(sp)
    .endif
    SX a0, 8*XLEN(sp)
    SX a1, 9*XLEN(sp)
    SX a2, 10*XLEN(sp)
    SX a3, 11*XLEN(sp)
    SX a4, 12*XLEN(sp)
    SX a5, 13*XLEN(sp)
    SX s0, 16*XLEN(sp)
    csrr t0, {epc}
    SX t0, SLOT_MEPC(sp)
    csrr t0, {status}
    SX t0, SLOT_MSTATUS(sp)
    .if HERMES_FPU
    FP_IF_IN_FRAME t0, 9f
    FP_CALLER_SAVED FSX, sp
    frcsr t1
    sw t1, FP_TRAP_FCSR(sp)
    # What's in them now is saved, until something writes them again.
    FS_SET {status}, FS_CLEAN
    LX t0, SLOT_MSTATUS(sp)
9:
    .endif

    mv s0, sp
    csrr a0, {cause}
    bltz a0, 5f

    li t1, MSTATUS_MPP
    and t1, t0, t1
    beqz t1, 3f

    .if HERMES_PAGING
    csrr a1, {tval}
    mv a2, t0
    call hermes_arch_page_fault
    bnez a0, 6f
    csrr a0, {cause}
    .endif
    # A synchronous exception in the kernel is otherwise always fatal.
    .if HERMES_COREDUMP
    # Every register as it was, for a core dump, x0 to x31 and then the PC: Zephyr's layout. What the
    # trap saved is in the frame, and s1 to s11 are still as they were. t0 and t1 are in the frame.
    la t1, hermes_fault_regs
    SX zero, 0*XLEN(t1)
    FAULT_COPY 0, 1
    FAULT_COPY 21, 2
    FAULT_COPY 19, 3
    FAULT_COPY 20, 4
    FAULT_COPY 1, 5
    FAULT_COPY 2, 6
    FAULT_COPY 3, 7
    FAULT_COPY 16, 8
    FAULT_COPY 8, 10
    FAULT_COPY 9, 11
    FAULT_COPY 10, 12
    FAULT_COPY 11, 13
    FAULT_COPY 12, 14
    FAULT_COPY 13, 15
    FAULT_COPY 17, 32
    SX s1, 9*XLEN(t1)
    .if !HERMES_RV32E
    FAULT_COPY 14, 16
    FAULT_COPY 15, 17
    FAULT_COPY 4, 28
    FAULT_COPY 5, 29
    FAULT_COPY 6, 30
    FAULT_COPY 7, 31
    SX s2, 18*XLEN(t1)
    SX s3, 19*XLEN(t1)
    SX s4, 20*XLEN(t1)
    SX s5, 21*XLEN(t1)
    SX s6, 22*XLEN(t1)
    SX s7, 23*XLEN(t1)
    SX s8, 24*XLEN(t1)
    SX s9, 25*XLEN(t1)
    SX s10, 26*XLEN(t1)
    SX s11, 27*XLEN(t1)
    .endif
    li t0, 1
    SX t0, 33*XLEN(t1)
    .endif
    csrr a1, {epc}
    # The frame pointer the fault left, for a backtrace to start from: it was the trap frame's.
    LX s0, 16*XLEN(s0)
    IRQ_STACK_TOP
    call hermes_fatal
3:
    li t1, CAUSE_USER_ECALL
    beq a0, t1, 4f
    .if HERMES_PAGING
    csrr a1, {tval}
    mv a2, t0
    call hermes_arch_page_fault
    bnez a0, 6f
    csrr a0, {cause}
    .endif
    csrr a1, {tval}
    call hermes_user_fault
    # It doesn't return here: this thread never runs again.
    unimp
4:
    # A system call runs like any kernel code, preemptible on the thread's kernel stack.
    LX t0, SLOT_MEPC(sp)
    addi t0, t0, 4
    SX t0, SLOT_MEPC(sp)
    csrsi {status}, STATUS_IE
    LX a0, SLOT_A7(sp)
    LX a1, SLOT_A0(s0)
    LX a2, SLOT_A1(s0)
    LX a3, SLOT_A2(s0)
    LX a4, SLOT_A3(s0)
    call hermes_syscall
    SX a0, SLOT_A0(s0)
    csrci {status}, STATUS_IE
    j 6f
5:
    IRQ_STACK_TOP
    .if HERMES_NESTED
    # A handler that's let this in is on the interrupt stack already, and goes on from where it is.
    # The frame is just below the stack pointer the trap came with: it's on this hart's stack if it's
    # below the top by less than the stack's size.
    sub t0, sp, s0
    li t1, ISR_STACK_SIZE
    bgeu t0, t1, 1002f
    mv sp, s0
1002:
    .endif
    slli a0, a0, 1
    srli a0, a0, 1
    call hermes_irq
    mv sp, s0
    call hermes_irq_exit
6:
    LX t0, SLOT_MEPC(sp)
    csrw {epc}, t0
    LX t0, SLOT_MSTATUS(sp)
    .if HERMES_FPU
    FP_IF_IN_FRAME t0, 9f
    FP_CALLER_SAVED FLX, sp
    lw t1, FP_TRAP_FCSR(sp)
    fscsr t1
9:
    .endif
    csrw {status}, t0
    li t1, MSTATUS_MPP
    and t0, t0, t1
    bnez t0, 7f
    addi t0, sp, TRAP_FRAME
    csrw {scratch}, t0
    .if HERMES_S_MODE
    la t0, __riscv_user_satp
    LX t0, 0(t0)
    csrw satp, t0
    sfence.vma
    .endif
7:
    LX gp, SLOT_GP(sp)
    .if !HERMES_TP_CPU
    # With tp the hart's number, it's this hart's, not whichever one the trap was taken on.
    LX tp, SLOT_TP(sp)
    .endif
    LX ra, 0*XLEN(sp)
    LX t0, 1*XLEN(sp)
    LX t1, 2*XLEN(sp)
    LX t2, 3*XLEN(sp)
    .if !HERMES_RV32E
    LX t3, 4*XLEN(sp)
    LX t4, 5*XLEN(sp)
    LX t5, 6*XLEN(sp)
    LX t6, 7*XLEN(sp)
    LX a6, 14*XLEN(sp)
    LX a7, 15*XLEN(sp)
    .endif
    LX a0, 8*XLEN(sp)
    LX a1, 9*XLEN(sp)
    LX a2, 10*XLEN(sp)
    LX a3, 11*XLEN(sp)
    LX a4, 12*XLEN(sp)
    LX a5, 13*XLEN(sp)
    LX s0, 16*XLEN(sp)
    LX sp, SLOT_SP(sp)
    TRAP_RETURN

    .if HERMES_S_MODE
    # Last of the way to user mode for the first time, with everything else in place.
    .global __enter_user_tail
__enter_user_tail:
    la t0, __riscv_user_satp
    LX t0, 0(t0)
    csrw satp, t0
    sfence.vma
    li t0, 0
    sret
    .balign 4096
    .global __trap_page_end
__trap_page_end:
    .endif

    # hermes_switch(from: *mut Context, to: *const Context)
    # Its own section, so images without threads can drop it.
    .section .text.switch, "ax"
    .equ SWITCH_REGS, 13
    # fs0 to fs11 after the rest, then fcsr in a word of its own.
    .equ FP_SWITCH, ((SWITCH_REGS * XLEN + 7) / 8) * 8
    .equ FP_SWITCH_FCSR, FP_SWITCH + 12 * FLEN
    .equ FP_SWITCH_SIZE, HERMES_FPU * (12 * FLEN + 8)
    .equ SWITCH_FRAME, ((FP_SWITCH + FP_SWITCH_SIZE + 15) / 16) * 16

    .global hermes_switch
hermes_switch:
    addi sp, sp, -SWITCH_FRAME
    SX ra, 0*XLEN(sp)
    SX s0, 1*XLEN(sp)
    SX s1, 2*XLEN(sp)
    .if !HERMES_RV32E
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
    .endif
    .if HERMES_FPU
    # Always: FS can't say whether they're already where this thread keeps them, as nothing else
    # keeps these but this frame.
    FP_CALLEE_SAVED FSX, sp
    frcsr t0
    sw t0, FP_SWITCH_FCSR(sp)
    .endif
    SX sp, 0(a0)
    LX sp, 0(a1)
    LX ra, 0*XLEN(sp)
    LX s0, 1*XLEN(sp)
    LX s1, 2*XLEN(sp)
    .if !HERMES_RV32E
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
    .endif
    .if HERMES_FPU
    FP_CALLEE_SAVED FLX, sp
    lw t0, FP_SWITCH_FCSR(sp)
    fscsr t0
    # A call has just returned, so nothing that's not kept is in use: a trap needn't save any.
    FS_SET {status}, FS_CLEAN
    .endif
    addi sp, sp, SWITCH_FRAME
    ret

    # First run of a thread: s0 holds its argument.
    .global __thread_start
__thread_start:
    .if HERMES_FPU
    # What a call may change, which may be the last thread's: the switch frame had zeroes for the rest.
    .irp r, f0,f1,f2,f3,f4,f5,f6,f7,f10,f11,f12,f13,f14,f15,f16,f17,f28,f29,f30,f31
    FZERO \r
    .endr
    FS_SET {status}, FS_CLEAN
    .endif
    mv a0, s0
    csrsi {status}, STATUS_IE
    call {thread_main}
    "#,
    thread_main = sym hermes_thread_main,
    s_mode = const cfg!(CONFIG_RISCV_S_MODE) as u32,
    sbi = const cfg!(CONFIG_RISCV_S_MODE_EXTERNAL_SBI) as u32,
    rv32e = const cfg!(CONFIG_RISCV_ISA_RV32E) as u32,
    mm = const cfg!(CONFIG_MM) as u32,
    pmp_guard = const cfg!(CONFIG_PMP_STACK_GUARD) as u32,
    paging = const cfg!(CONFIG_DEMAND_PAGING) as u32,
    coredump = const cfg!(CONFIG_DEBUG_COREDUMP) as u32,
    status = const csr::STATUS,
    scratch = const csr::SCRATCH,
    epc = const csr::EPC,
    cause = const csr::CAUSE,
    tval = const csr::TVAL,
    status_ie = const csr::STATUS_IE,
    status_pp = const csr::STATUS_PP,
    boot_hart = const hermes_config::RV_BOOT_HART,
    smp = const cfg!(CONFIG_SMP) as u32,
    nested = const cfg!(CONFIG_NESTED_INTERRUPTS) as u32,
    fpu = const FPU as u32,
    cpus = const hermes_config::MP_MAX_NUM_CPUS,
    isr_stack_size = const hermes_config::ISR_STACK_SIZE,
    clint = const CLINT_MSIP,
);

/// Where each hart's software interrupt register is, for those that have them looked at. Harts have to
/// be told by that when they're started: see `Cpu::start_cpu`.
#[cfg(all(CONFIG_SMP, not(CONFIG_RISCV_S_MODE_EXTERNAL_SBI)))]
const CLINT_MSIP: usize = hermes_dt::labels::clint::REG_ADDR;
#[cfg(any(not(CONFIG_SMP), CONFIG_RISCV_S_MODE_EXTERNAL_SBI))]
const CLINT_MSIP: usize = 0;

#[cfg(CONFIG_SMP)]
const _: () = assert!(
    hermes_config::RV_BOOT_HART == 0,
    "CPU numbers are hart numbers, and the first has to be 0"
);

/// Every hart's interrupt stack, by number, each one growing down from the end of its part.
#[cfg(CONFIG_SMP)]
#[repr(C, align(16))]
struct IrqStacks([[u8; hermes_config::ISR_STACK_SIZE as usize]; hermes_config::MP_MAX_NUM_CPUS as usize]);

// SAFETY: for the assembly: each part is only used by one hart, with interrupts masked.
#[cfg(CONFIG_SMP)]
#[unsafe(no_mangle)]
static mut __smp_irq_stacks: IrqStacks =
    IrqStacks([[0; hermes_config::ISR_STACK_SIZE as usize]; hermes_config::MP_MAX_NUM_CPUS as usize]);

/// What a hart waits for at reset: the stack it's to run on. Each is written once before its hart has
/// been told to look. In `.data`, or the first hart would clear them, while they're being looked at.
#[cfg(all(CONFIG_SMP, not(CONFIG_RISCV_S_MODE_EXTERNAL_SBI)))]
#[unsafe(no_mangle)]
#[unsafe(link_section = ".data.hart_stacks")]
static mut __riscv_hart_stacks: [usize; hermes_config::MP_MAX_NUM_CPUS as usize] =
    [0; hermes_config::MP_MAX_NUM_CPUS as usize];

/// Works out what a fault was, and sends those that page tables could have caused to the kernel.
#[cfg(CONFIG_DEMAND_PAGING)]
#[unsafe(no_mangle)]
extern "C" fn hermes_arch_page_fault(cause: usize, address: usize, status: usize) -> usize {
    use hermes_arch_api::{FAULT_EXECUTE, FAULT_INTERRUPTS_ON, FAULT_USER, FAULT_WRITE, hermes_page_fault};
    const SPIE: usize = 1 << 5;
    let mut flags = match cause {
        12 => FAULT_EXECUTE,
        13 => 0,
        15 => FAULT_WRITE,
        _ => return 0,
    };
    if status & csr::STATUS_PP == 0 {
        flags |= FAULT_USER;
    }
    if status & SPIE != 0 {
        flags |= FAULT_INTERRUPTS_ON;
    }
    // SAFETY: the trap path saved everything, so this is thread level on this thread's stack.
    usize::from(unsafe { hermes_page_fault(address, flags) })
}

// The way into supervisor mode: everything machine mode can hand over, it does, and it's left doing just
// the two things that can't be handed over, with its own bit of stack. Machine mode's timer interrupt
// can't be delegated, so it's turned into a supervisor one, and turned off till asked for again.
#[cfg(all(CONFIG_RISCV_S_MODE, not(CONFIG_RISCV_S_MODE_EXTERNAL_SBI)))]
global_asm!(
    r#"
    # All of memory, in one NAPOT entry: supervisor mode's accesses are the page tables' to judge.
    .equ PMP_ALL, 0x1f
    .equ MIDELEG_ALL_SUPERVISOR, (1 << 1) | (1 << 5) | (1 << 9)
    # Exceptions: all but what comes from supervisor mode by ecall and what's only ever machine mode's.
    .equ MEDELEG_ALL, 0xb1ff
    .equ MEDELEG_GUEST, (1 << 10) | (1 << 20) | (1 << 21) | (1 << 22) | (1 << 23)
    .equ HERMES_HYP, {hyp}
    .equ HERMES_SSTC, {sstc}
    .equ HERMES_SSEED, {sseed}
    .equ MSECCFG_SSEED, 1 << 9
    .equ MIP_STIP, 1 << 5
    .equ MIE_MTIE, 1 << 7
    .equ MSTATUS_MPP_S, 1 << 11
    .equ SSTATUS_SUM, 1 << 18
    .equ CAUSE_INTERRUPT_TIMER, 7
    .equ CAUSE_SUPERVISOR_ECALL, 9
    .equ MTIMECMP, {mtimecmp}
    .equ SIFIVE_TEST, 0x100000

    .section .text.boot, "ax"
__shim_start:
    li t0, -1
    csrw pmpaddr0, t0
    li t0, PMP_ALL
    csrw pmpcfg0, t0
    li t0, MIDELEG_ALL_SUPERVISOR
    csrw mideleg, t0
    li t0, MEDELEG_ALL
    .if HERMES_HYP
    # And what guests in VS-mode cause, for the hypervisor: their ecalls, their guest-page faults, and
    # what's a virtual instruction.
    li t1, MEDELEG_GUEST
    or t0, t0, t1
    .endif
    csrw medeleg, t0
    li t0, 7
    csrw mcounteren, t0
    .if HERMES_SSTC
    # stimecmp, and vstimecmp, become supervisor mode's and guests' own. From here on, mip.STIP is
    # what stimecmp says, and not this shim's to set.
    li t0, 1
    slli t0, t0, 63
    csrs menvcfg, t0
    .endif
    .if HERMES_SSEED
    # Zkr's seed CSR, for supervisor mode to take entropy from, which only machine mode can otherwise. A hart
    # without mseccfg, which has neither Zkr nor Smepmp, traps on it: mtvec is pointed past it first, so that's
    # passed over, and the driver's first read of seed is the fault that says so.
    la t0, 1f
    csrw mtvec, t0
    li t0, MSECCFG_SSEED
    csrs 0x747, t0
    .balign 4
1:
    .endif
    la t0, __shim_stack_top
    csrw mscratch, t0
    la t0, __shim_trap
    csrw mtvec, t0
    csrw satp, zero
    la t0, __s_start
    csrw mepc, t0
    li t0, MSTATUS_MPP_S
    csrw mstatus, t0
    li t0, SSTATUS_SUM
    csrs mstatus, t0
    .if {fpu}
    li t0, 1 << 13
    csrs mstatus, t0
    .endif
    mret

    .balign 4
__shim_trap:
    csrrw sp, mscratch, sp
    addi sp, sp, -4*XLEN
    SX t0, 0*XLEN(sp)
    SX t1, 1*XLEN(sp)
    csrr t0, mcause
    bltz t0, 2f
    li t1, CAUSE_SUPERVISOR_ECALL
    bne t0, t1, 9f
    csrr t0, mepc
    addi t0, t0, 4
    csrw mepc, t0
    # Zero: set the timer, to a0 and a1 on RV32. One: end, with what's in a0 for the test device.
    bnez a7, 3f
    li t0, MTIMECMP
    .if XLEN == 8
    sd a0, 0(t0)
    .else
    li t1, -1
    sw t1, 0(t0)
    sw a1, 4(t0)
    sw a0, 0(t0)
    .endif
    li t0, MIP_STIP
    csrc mip, t0
    li t0, MIE_MTIE
    csrs mie, t0
    j 8f
2:  slli t0, t0, 1
    srli t0, t0, 1
    li t1, CAUSE_INTERRUPT_TIMER
    bne t0, t1, 9f
    li t0, MIP_STIP
    csrs mip, t0
    li t0, MIE_MTIE
    csrc mie, t0
    j 8f
3:  li t0, SIFIVE_TEST
    sw a0, 0(t0)
7:  wfi
    j 7b
8:  LX t0, 0*XLEN(sp)
    LX t1, 1*XLEN(sp)
    addi sp, sp, 4*XLEN
    csrrw sp, mscratch, sp
    mret
9:  # Nothing else should ever get here, and there's no-one to tell but the test device.
    li t0, SIFIVE_TEST
    li t1, 0x13333
    sw t1, 0(t0)
    j 7b

    .section .bss.shim, "aw", @nobits
    .balign 16
    .skip 256
__shim_stack_top:

    .section .text.boot, "ax"
    "#,
    mtimecmp = const MTIMECMP_ADDRESS,
    hyp = const cfg!(CONFIG_RISCV_ISA_EXT_H) as u32,
    sstc = const cfg!(CONFIG_RISCV_ISA_EXT_SSTC) as u32,
    sseed = const cfg!(CONFIG_ENTROPY_RISCV_ZKR) as u32,
    fpu = const FPU as u32,
);

/// As the machine's timer compare register is the shim's alone, this is the way to set it.
#[cfg(all(CONFIG_RISCV_S_MODE, not(CONFIG_RISCV_S_MODE_EXTERNAL_SBI)))]
const MTIMECMP_ADDRESS: usize =
    hermes_dt::labels::clint::REG_ADDR + 0x4000 + hermes_dt::labels::clint::HART as usize * 8;

#[cfg(all(CONFIG_RISCV_S_MODE, not(CONFIG_RISCV_S_MODE_EXTERNAL_SBI)))]
const SHIM_SET_TIMER: usize = 0;
#[cfg(all(CONFIG_RISCV_S_MODE, not(CONFIG_RISCV_S_MODE_EXTERNAL_SBI)))]
const SHIM_END: usize = 1;

/// Asks the machine-mode shim for the next timer interrupt, and clears any that's pending.
#[cfg(all(CONFIG_RISCV_S_MODE, not(CONFIG_RISCV_S_MODE_EXTERNAL_SBI)))]
pub fn shim_set_timer(value: u64) {
    // SAFETY: the shim takes this, changes only the timer's registers, and comes back.
    unsafe {
        asm!(
            "ecall",
            in("a0") value as usize,
            in("a1") (value >> 32) as usize,
            in("a7") SHIM_SET_TIMER,
            options(nostack),
        )
    };
}

#[cfg(all(CONFIG_RISCV_S_MODE, not(CONFIG_RISCV_S_MODE_EXTERNAL_SBI)))]
fn shim_end(value: u32) -> ! {
    // SAFETY: the shim hands this to the test device.
    unsafe {
        asm!(
            "ecall",
            in("a0") value as usize,
            in("a7") SHIM_END,
            options(nostack, noreturn),
        )
    };
}

/// The SBI, for the drivers: the timer's TIME extension and the interrupt controller's IPI.
#[cfg(CONFIG_RISCV_S_MODE_EXTERNAL_SBI)]
pub use hermes_pm_cpu_ops::sbi;

/// What the way into user mode sets the MMU to, and the way out of it. See `memprot::riscv_sv`.
#[cfg(CONFIG_RISCV_S_MODE)]
#[unsafe(no_mangle)]
pub static mut __riscv_user_satp: usize = 0;
#[cfg(CONFIG_RISCV_S_MODE)]
#[unsafe(no_mangle)]
pub static mut __riscv_kernel_satp: usize = 0;

unsafe extern "C" {
    fn __trap_entry();
    fn __thread_start();
    fn hermes_switch(from: *mut Context, to: *const Context);
    #[cfg(CONFIG_RISCV_S_MODE)]
    fn __enter_user_tail() -> !;
}

const STATUS_IE: usize = csr::STATUS_IE;

/// Zephyr's `semihost_exec`: the call `op`, on the block of words at `args`, and what the host
/// answered. The trap is `ebreak` between `slli x0, x0, 0x1f` and `srai x0, x0, 7`, which is what
/// tells QEMU, or a debugger, that it's a call and not a breakpoint: all three uncompressed, and in
/// one page, which the alignment sees to.
///
/// # Safety
///
/// `args` is the block `op` reads, and whatever it names the host may write: a buffer for a read.
#[cfg(CONFIG_SEMIHOST)]
pub unsafe fn semihost_exec(op: usize, args: *mut usize) -> isize {
    let result: isize;
    // SAFETY: a semihosting call; the host reads the block and what it points to, as the caller
    // says it may, and writes only a0.
    unsafe {
        asm!(
            ".option push",
            ".option norvc",
            ".balign 16",
            "slli x0, x0, 0x1f",
            "ebreak",
            "srai x0, x0, 7",
            ".option pop",
            inout("a0") op => result,
            in("a1") args,
            options(nostack),
        );
    }
    result
}

/// The test device on QEMU's `virt`.
#[cfg(not(CONFIG_RISCV_SEMIHOSTING_EXIT))]
mod board {
    use super::ExitCode;

    #[cfg(any(not(CONFIG_RISCV_S_MODE), CONFIG_RISCV_S_MODE_EXTERNAL_SBI))]
    const SIFIVE_TEST: *mut u32 = 0x10_0000 as *mut u32;
    const SIFIVE_TEST_PASS: u32 = 0x5555;
    #[cfg(not(CONFIG_PM_CPU_OPS_SBI))]
    const SIFIVE_TEST_RESET: u32 = 0x7777;

    pub fn exit(code: ExitCode) {
        let value = match code {
            ExitCode::Success => SIFIVE_TEST_PASS,
            ExitCode::Failure => 0x3333 | (1 << 16),
        };
        write(value);
    }

    #[cfg(not(CONFIG_PM_CPU_OPS_SBI))]
    pub fn reset() {
        write(SIFIVE_TEST_RESET);
    }

    /// Only machine mode has this, so from supervisor mode it has to be asked.
    #[cfg(all(CONFIG_RISCV_S_MODE, not(CONFIG_RISCV_S_MODE_EXTERNAL_SBI)))]
    fn write(value: u32) {
        super::shim_end(value);
    }

    /// OpenSBI leaves the test device to supervisor mode, as its own way to reset and turn off. Ending
    /// with a failure has no SBI call, so this is how, as it's how a test ends either way.
    #[cfg(any(not(CONFIG_RISCV_S_MODE), CONFIG_RISCV_S_MODE_EXTERNAL_SBI))]
    fn write(value: u32) {
        // SAFETY: writing the finisher ends the machine, or resets it.
        unsafe { SIFIVE_TEST.write_volatile(value) };
    }
}

/// A machine with no test device: asking QEMU to stop, and a pin that resets it.
#[cfg(CONFIG_RISCV_SEMIHOSTING_EXIT)]
mod board {
    use super::{ExitCode, asm};

    const SYS_EXIT: usize = 0x18;
    const ADP_STOPPED_APPLICATION_EXIT: usize = 0x20026;
    const ADP_STOPPED_RUN_TIME_ERROR: usize = 0x20023;
    #[cfg(CONFIG_RISCV_GPIO_RESTART)]
    const GPIO_OUTPUT_ENABLE: usize = hermes_dt::labels::restart_gpio::REG_ADDR + 0x08;
    #[cfg(CONFIG_RISCV_GPIO_RESTART)]
    const GPIO_OUTPUT_VALUE: usize = hermes_dt::labels::restart_gpio::REG_ADDR + 0x0c;
    /// Active low.
    #[cfg(CONFIG_RISCV_GPIO_RESTART)]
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

    /// A machine with nothing that resets it ends instead, as having failed, not hanging.
    #[cfg(not(CONFIG_RISCV_GPIO_RESTART))]
    pub fn reset() {
        exit(ExitCode::Failure);
    }

    #[cfg(CONFIG_RISCV_GPIO_RESTART)]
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
/// Whether each thread has floating point registers of its own: the ABI uses them.
const FPU: bool = cfg!(CONFIG_FPU);
/// Whether tp is the hart's number, the kernel's alone: with SMP under the firmware, as supervisor mode can't read
/// mhartid. See `Cpu::cpu_id`.
#[cfg(not(CONFIG_RISCV_ISA_RV32E))]
const TP_CPU: bool = cfg!(all(CONFIG_SMP, CONFIG_RISCV_S_MODE_EXTERNAL_SBI));
const FLEN: usize = if cfg!(CONFIG_CPU_HAS_FPU_DOUBLE_PRECISION) {
    8
} else {
    4
};
/// fs0 to fs11 and fcsr, after the rest, as the assembly has them.
const FP_SWITCH_SIZE: usize = if FPU { 12 * FLEN + 8 } else { 0 };
const SWITCH_FRAME: usize = ((SWITCH_REGS * XLEN).next_multiple_of(8) + FP_SWITCH_SIZE).next_multiple_of(16);

pub struct Cpu;

// SAFETY: the exit address is that of the QEMU `virt` machine, and the assembly
// above follows the contract described on each trait method.
unsafe impl Arch for Cpu {
    type IrqKey = usize;

    fn init() {
        // SAFETY: points traps at the handler above, which is 4-byte aligned, so
        // the low bits select direct mode.
        #[cfg(not(CONFIG_RISCV_S_MODE))]
        unsafe {
            asm!("csrw mtvec, {}", in(reg) __trap_entry as *const () as usize)
        };
        // SAFETY: as above.
        #[cfg(CONFIG_RISCV_S_MODE)]
        unsafe {
            asm!("csrw stvec, {}", in(reg) __trap_entry as *const () as usize)
        };
    }

    #[cfg(all(CONFIG_SMP, not(CONFIG_RISCV_S_MODE_EXTERNAL_SBI)))]
    #[inline(always)]
    fn cpu_id() -> usize {
        let hart: usize;
        // SAFETY: reads a read-only CSR. The kernel is in machine mode wherever this is a build's choice.
        unsafe { asm!("csrr {}, mhartid", out(reg) hart, options(nomem, nostack, preserves_flags)) };
        hart
    }

    /// Supervisor mode can't read mhartid, so each hart keeps its number in tp, from where it started:
    /// nothing else in the kernel writes tp, and a trap leaves it as it is.
    #[cfg(all(CONFIG_SMP, CONFIG_RISCV_S_MODE_EXTERNAL_SBI))]
    #[inline(always)]
    fn cpu_id() -> usize {
        let hart: usize;
        // SAFETY: reads a register.
        unsafe { asm!("mv {}, tp", out(reg) hart, options(nomem, nostack, preserves_flags)) };
        hart
    }

    /// By the firmware: HSM's hart_start, through `PM_CPU_OPS`, with its stack in what it finds in a1.
    ///
    /// A hart that won the firmware's lottery and isn't hart 0 starts hart 0 and then stops itself, as two
    /// calls: see `_start`. Hart 0 can get here before the second has happened, when HSM still has that
    /// hart started. So a hart that's already on is waited for, as long as HSM says it's on its way to
    /// stopped, or is, and asked again once it has.
    #[cfg(all(CONFIG_SMP, CONFIG_RISCV_S_MODE_EXTERNAL_SBI))]
    fn start_cpu(cpu: usize, stack_top: *mut u8) -> bool {
        use hermes_pm_cpu_ops::{Error, HartState, hart_state};
        unsafe extern "C" {
            fn __sbi_secondary_start();
        }
        const POLLS: u32 = 1_000_000;
        let start = || {
            // SAFETY: `__sbi_secondary_start` is where the port has a hart start, from HSM, with its stack
            // in a1, which is the kernel's boot stack for that hart alone.
            unsafe {
                hermes_pm_cpu_ops::cpu_on(
                    cpu,
                    __sbi_secondary_start as *const () as usize,
                    stack_top as usize & !15,
                )
            }
        };
        match start() {
            Ok(()) => return true,
            Err(Error::AlreadyOn) => {}
            Err(_) => return false,
        }
        for _ in 0..POLLS {
            match hart_state(cpu) {
                Ok(HartState::Stopped) => return start().is_ok(),
                Ok(HartState::StopPending | HartState::Started) => core::hint::spin_loop(),
                _ => return false,
            }
        }
        false
    }

    /// There's no firmware to ask. Every hart started when the machine did, and has been waiting at reset.
    #[cfg(all(CONFIG_SMP, not(CONFIG_RISCV_S_MODE_EXTERNAL_SBI)))]
    fn start_cpu(cpu: usize, stack_top: *mut u8) -> bool {
        // SAFETY: only that hart looks at this, and only for this. Its register is one of the CLINT's.
        unsafe {
            (&raw mut __riscv_hart_stacks)
                .cast::<usize>()
                .add(cpu)
                .write_volatile(stack_top as usize & !15);
            asm!("fence w, w", options(nostack));
            ((CLINT_MSIP + cpu * 4) as *mut u32).write_volatile(1);
        }
        true
    }

    #[cfg(CONFIG_SMP)]
    fn init_secondary() {
        Self::init();
    }

    fn irq_lock() -> usize {
        let previous: usize;
        // SAFETY: only clears MIE, or SIE.
        unsafe {
            asm!("csrrci {}, {status}, {ie}", out(reg) previous, status = const csr::STATUS, ie = const STATUS_IE)
        };
        previous & STATUS_IE
    }

    fn irq_unlock(key: usize) {
        if key != 0 {
            Self::irq_enable();
        }
    }

    fn irq_enable() {
        // SAFETY: only sets MIE, or SIE.
        unsafe { asm!("csrsi {status}, {ie}", status = const csr::STATUS, ie = const STATUS_IE) };
    }

    fn init_context(stack_top: *mut u8, arg: usize) -> Context {
        let sp = (stack_top as usize & !15) - SWITCH_FRAME;
        let frame = sp as *mut usize;
        // SAFETY: the caller owns the stack, and the frame fits below its top.
        unsafe {
            // All of it, so that a thread's floating point registers start as zeroes.
            frame.cast::<u8>().write_bytes(0, SWITCH_FRAME);
            frame.add(0).write(__thread_start as *const () as usize);
            frame.add(1).write(arg);
        }
        Context { sp }
    }

    #[cfg(CONFIG_RISCV_S_MODE)]
    unsafe fn enter_user(pc: usize, arg: usize, user_sp: usize, kernel_sp: usize) -> ! {
        // SAFETY: as below, with `sret` by way of the page that can do that, once on user mode's map.
        unsafe {
            asm!(
                "csrci sstatus, 2",
                ".if {fpu}",
                ".irp r, f0,f1,f2,f3,f4,f5,f6,f7,f8,f9,f10,f11,f12,f13,f14,f15,f16,f17,f18,f19,f20,f21,f22,f23,f24,f25,f26,f27,f28,f29,f30,f31",
                ".if {flen} == 8", "fcvt.d.w \\r, zero", ".else", "fcvt.s.w \\r, zero", ".endif",
                ".endr",
                "fscsr zero",
                "li t0, 0x6000",
                "csrc sstatus, t0",
                "li t0, 0x2000",
                "csrs sstatus, t0",
                ".endif",
                "csrw sepc, {pc}",
                "csrw sscratch, {kernel_sp}",
                "li t0, 0x100",
                "csrc sstatus, t0",
                "li t0, 0x20",
                "csrs sstatus, t0",
                "mv sp, {user_sp}",
                "li ra, 0", "li gp, 0", "li tp, 0",
                "li t1, 0", "li t2, 0", "li t3, 0", "li t4, 0", "li t5, 0",
                "li s0, 0", "li s1, 0", "li s2, 0", "li s3, 0", "li s4, 0", "li s5, 0",
                "li s6, 0", "li s7, 0", "li s8, 0", "li s9, 0", "li s10, 0", "li s11, 0",
                "li a1, 0", "li a2, 0", "li a3, 0", "li a4, 0", "li a5, 0", "li a6, 0", "li a7, 0",
                "jr t6",
                pc = in(reg) pc,
                kernel_sp = in(reg) kernel_sp,
                user_sp = in(reg) user_sp,
                in("t6") __enter_user_tail as *const () as usize,
                in("a0") arg,
                fpu = const FPU as u32,
                flen = const FLEN,
                options(noreturn),
            )
        }
    }

    #[cfg(CONFIG_RISCV_ISA_RV32E)]
    unsafe fn enter_user(_pc: usize, _arg: usize, _user_sp: usize, _kernel_sp: usize) -> ! {
        unreachable!("this port has no user mode on RV32E: CONFIG_USERSPACE isn't set")
    }

    #[cfg(not(any(CONFIG_RISCV_S_MODE, CONFIG_RISCV_ISA_RV32E)))]
    unsafe fn enter_user(pc: usize, arg: usize, user_sp: usize, kernel_sp: usize) -> ! {
        // SAFETY: mret goes to `pc` in user mode with interrupts on, per mstatus below, and
        // from there on traps use `kernel_sp`. Nothing of the kernel's stays in a register.
        unsafe {
            asm!(
                "csrci mstatus, 8",
                ".if {fpu}",
                ".irp r, f0,f1,f2,f3,f4,f5,f6,f7,f8,f9,f10,f11,f12,f13,f14,f15,f16,f17,f18,f19,f20,f21,f22,f23,f24,f25,f26,f27,f28,f29,f30,f31",
                ".if {flen} == 8", "fcvt.d.w \\r, zero", ".else", "fcvt.s.w \\r, zero", ".endif",
                ".endr",
                "fscsr zero",
                "li t0, 0x6000",
                "csrc mstatus, t0",
                "li t0, 0x2000",
                "csrs mstatus, t0",
                ".endif",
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
                fpu = const FPU as u32,
                flen = const FLEN,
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
        unsafe { asm!("csrr {}, {cycle}", out(reg) low, cycle = const csr::CYCLE) };
        low as u64
    }

    fn exit(code: ExitCode) -> ! {
        board::exit(code);
        loop {
            // SAFETY: wfi has no memory effects.
            unsafe { asm!("wfi") };
        }
    }

    /// In machine mode, with the hart's number in a0 as from reset, as `_start` reads it. From
    /// supervisor mode there's no way back to machine mode's view of the machine, so not there.
    #[cfg(not(CONFIG_RISCV_S_MODE))]
    unsafe fn boot_image(entry: usize) -> ! {
        // SAFETY: the caller has an image at `entry`; `fence.i` makes what was written there fetchable.
        unsafe {
            asm!(
                "csrw mie, zero",
                "csrci mstatus, 8",
                "fence rw, rw",
                "fence.i",
                "csrr a0, mhartid",
                "li a1, 0",
                "jr t0",
                in("t0") entry,
                options(noreturn, nostack),
            )
        }
    }

    /// There's the one reset either way, so the two kinds are the same here.
    #[cfg(not(CONFIG_PM_CPU_OPS_SBI))]
    fn reset(_kind: ResetKind) -> ! {
        board::reset();
        loop {
            // SAFETY: wfi has no memory effects.
            unsafe { asm!("wfi") };
        }
    }

    /// The firmware's SRST, through `PM_CPU_OPS`, which takes the kind. The test device could reset
    /// the machine too, but asking the firmware is the point: if it won't, that's a failure.
    #[cfg(CONFIG_PM_CPU_OPS_SBI)]
    fn reset(kind: ResetKind) -> ! {
        hermes_pm_cpu_ops::system_reset(matches!(kind, ResetKind::Warm));
        Self::exit(ExitCode::Failure)
    }

    /// The only off switch there is, on either way of doing these: it stops the machine, and with
    /// QEMU, QEMU.
    #[cfg(not(CONFIG_PM_CPU_OPS_SBI))]
    fn power_off() -> ! {
        Self::exit(ExitCode::Success)
    }

    /// The firmware's SRST, which on QEMU's virt OpenSBI does by the test device, as above. If it
    /// won't, that's a failure.
    #[cfg(CONFIG_PM_CPU_OPS_SBI)]
    fn power_off() -> ! {
        hermes_pm_cpu_ops::system_off();
        Self::exit(ExitCode::Failure)
    }

    fn coredump_target() -> u16 {
        // Zephyr's COREDUMP_TGT_RISC_V.
        4
    }

    #[cfg(CONFIG_DEBUG_COREDUMP)]
    fn coredump_registers(out: &mut [u8]) -> Option<(u16, usize)> {
        coredump::registers(out)
    }

    #[cfg(CONFIG_RISCV_ISA_RV32E)]
    fn probe_regs_survive_preemption(seed: usize, iterations: usize) -> bool {
        let ok: usize;
        // SAFETY: as in the other version of this, with the registers there are. a5 and a4 hold the
        // seed and the counter.
        unsafe {
            asm!(
                "addi sp, sp, -16",
                "sw ra, 0(sp)", "sw s0, 4(sp)", "sw gp, 8(sp)", "sw tp, 12(sp)",
                "addi gp, a5, 28",
                "addi tp, a5, 29",
                "addi ra, a5, 1",
                "addi t0, a5, 2",
                "addi t1, a5, 3",
                "addi t2, a5, 4",
                "addi a1, a5, 9",
                "addi a2, a5, 10",
                "addi a3, a5, 11",
                "addi s0, a5, 16",
                "2:",
                "addi a0, ra, -1", "bne a0, a5, 3f",
                "addi a0, t0, -2", "bne a0, a5, 3f",
                "addi a0, t1, -3", "bne a0, a5, 3f",
                "addi a0, t2, -4", "bne a0, a5, 3f",
                "addi a0, a1, -9", "bne a0, a5, 3f",
                "addi a0, a2, -10", "bne a0, a5, 3f",
                "addi a0, a3, -11", "bne a0, a5, 3f",
                "addi a0, s0, -16", "bne a0, a5, 3f",
                "addi a0, gp, -28", "bne a0, a5, 3f",
                "addi a0, tp, -29", "bne a0, a5, 3f",
                "addi a4, a4, -1",
                "bnez a4, 2b",
                "li a0, 1",
                "j 4f",
                "3:",
                "li a0, 0",
                "4:",
                "lw ra, 0(sp)", "lw s0, 4(sp)", "lw gp, 8(sp)", "lw tp, 12(sp)",
                "addi sp, sp, 16",
                inout("a5") seed => _,
                inout("a4") iterations => _,
                out("a0") ok,
                out("a1") _, out("a2") _, out("a3") _,
                out("t0") _, out("t1") _, out("t2") _,
            );
        }
        ok != 0
    }

    #[cfg(CONFIG_RISCV_ISA_RV32E)]
    fn probe_clobber_caller_saved() {
        // SAFETY: every register written is declared as clobbered.
        unsafe {
            asm!(
                "li ra, -1", "li t0, -1", "li t1, -1", "li t2, -1",
                "li a0, -1", "li a1, -1", "li a2, -1", "li a3, -1", "li a4, -1", "li a5, -1",
                out("ra") _, out("t0") _, out("t1") _, out("t2") _,
                out("a0") _, out("a1") _, out("a2") _, out("a3") _, out("a4") _, out("a5") _,
            );
        }
    }

    #[cfg(CONFIG_RISCV_ISA_RV32E)]
    fn probe_regs_survive_switch(seed: usize, f: extern "C" fn()) -> bool {
        let ok: usize;
        // SAFETY: as in the other version of this: s0 and s1 are all that's callee-saved here.
        unsafe {
            asm!(
                "addi sp, sp, -16",
                "sw s0, 0(sp)", "sw s1, 4(sp)",
                "mv s0, a1",
                "addi s1, s0, 1",
                "jalr a2",
                "li a0, 0",
                "addi t0, s1, -1", "bne t0, s0, 3f",
                "li a0, 1",
                "3:",
                "lw s0, 0(sp)", "lw s1, 4(sp)",
                "addi sp, sp, 16",
                inout("a1") seed => _,
                inout("a2") f => _,
                out("a0") ok,
                out("ra") _,
                out("a3") _, out("a4") _, out("a5") _,
                out("t0") _, out("t1") _, out("t2") _,
            );
        }
        ok != 0
    }

    #[cfg(not(CONFIG_RISCV_ISA_RV32E))]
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
                ".if !{tp_cpu}", "addi tp, t6, 29", ".endif",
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
                ".if !{tp_cpu}", "addi a0, tp, -29", "bne a0, t6, 3f", ".endif",
                "addi t5, t5, -1",
                "bnez t5, 2b",
                "li a0, 1",
                "j 4f",
                "3:",
                "li a0, 0",
                "4:",
                ".if {xlen} == 8",
                "ld ra, 0(sp)", "ld s0, 8(sp)", "ld gp, 16(sp)", ".if !{tp_cpu}", "ld tp, 24(sp)", ".endif",
                ".else",
                "lw ra, 0(sp)", "lw s0, 4(sp)", "lw gp, 8(sp)", ".if !{tp_cpu}", "lw tp, 12(sp)", ".endif",
                ".endif",
                "addi sp, sp, 32",
                xlen = const XLEN,
                tp_cpu = const TP_CPU as u32,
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

    #[cfg(not(CONFIG_RISCV_ISA_RV32E))]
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

    #[cfg(not(CONFIG_RISCV_ISA_RV32E))]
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

/// Registers as a fatal exception found them, saved by the trap path: x0 to x31, the PC, and a word
/// that's non-zero once they've been saved.
#[cfg(CONFIG_DEBUG_COREDUMP)]
mod coredump {
    const WORDS: usize = 33;

    #[unsafe(no_mangle)]
    static mut hermes_fault_regs: [usize; WORDS + 1] = [0; WORDS + 1];

    /// Zephyr's architecture block, version 3 with 32-bit registers and 4 with 64-bit: all 33 of them.
    /// RV32E's is version 3 too, as Zephyr's: x16 to x31 aren't there, and their slots stay zero, as
    /// the trap path never writes them.
    pub fn registers(out: &mut [u8]) -> Option<(u16, usize)> {
        // SAFETY: written only by the trap path on its way to a fatal error, which doesn't return, and
        // read by that error's handling. A plain copy of words.
        let saved = unsafe { core::ptr::read_volatile(&raw const hermes_fault_regs) };
        if saved[WORDS] == 0 {
            return None;
        }
        let width = size_of::<usize>();
        let length = WORDS * width;
        for (word, chunk) in saved[..WORDS].iter().zip(out.get_mut(..length)?.chunks_mut(width)) {
            chunk.copy_from_slice(&word.to_le_bytes());
        }
        Some((if width == 4 { 3 } else { 4 }, length))
    }
}
