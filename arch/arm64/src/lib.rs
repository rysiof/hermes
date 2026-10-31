//! AArch64 port: EL1 on QEMU `virt`.
#![no_std]

use core::arch::{asm, global_asm};
use hermes_arch_api::{Arch, Context, ExitCode, ResetKind, hermes_pick_switch};

// The MMU goes on before any Rust runs: with it off all memory is Device, where
// the unaligned accesses rustc assumes are legal would fault.
global_asm!(
    r#"
    .section .text.boot, "ax"
    .global _start
_start:
    msr daifset, #0xf

    // MAIR: index 0 Device-nGnRnE, index 1 Normal write-back.
    mov x0, #0xff00
    msr mair_el1, x0

    // TCR: 39-bit VA, 4K granule, write-back walks, 40-bit PA, TTBR1 walks off.
    ldr x0, =((25 << 0) | (1 << 8) | (1 << 10) | (3 << 12) | (1 << 23) | (2 << 32))
    msr tcr_el1, x0

    adrp x0, __boot_l1_table
    add x0, x0, :lo12:__boot_l1_table
    msr ttbr0_el1, x0
    isb

    // SCTLR: enable M, C and I; keep alignment checking off.
    mrs x0, sctlr_el1
    mov x1, #((1 << 0) | (1 << 2) | (1 << 12))
    orr x0, x0, x1
    bic x0, x0, #(1 << 1)
    msr sctlr_el1, x0
    isb

    adrp x0, __stack_top
    add x0, x0, :lo12:__stack_top
    mov sp, x0

    // Copy .data from its load address, a no-op when ROM and RAM coincide.
    ldr x0, =__data_start
    ldr x1, =__data_end
    ldr x2, =__data_load
1:  cmp x0, x1
    b.hs 2f
    ldrb w3, [x2], #1
    strb w3, [x0], #1
    b 1b
2:
    // Clear .bss.
    ldr x0, =__bss_start
    ldr x1, =__bss_end
3:  cmp x0, x1
    b.hs 4f
    strb wzr, [x0], #1
    b 3b
4:
    bl hermes_boot
5:  wfi
    b 5b

    .ltorg

    // Exception vectors: 16 slots of 0x80 bytes. Threads run on SP_EL1, so only the
    // current-EL-with-SPx group can be taken from normal operation.
    .section .text.trap, "ax"
    .balign 0x800
    .global __vectors
__vectors:
    .rept 4
    .balign 0x80
    b __fatal_entry
    .endr
    .balign 0x80
    b __fatal_entry             // sync, current EL, SPx
    .balign 0x80
    b __irq_entry               // IRQ, current EL, SPx
    .balign 0x80
    b __fatal_entry             // FIQ
    .balign 0x80
    b __fatal_entry             // SError
    .balign 0x80
    b __user_sync_entry         // sync, lower EL, AArch64
    .balign 0x80
    b __irq_entry               // IRQ, lower EL, AArch64
    .rept 6
    .balign 0x80
    b __fatal_entry
    .endr

__fatal_entry:
    mrs x0, esr_el1
    mrs x1, elr_el1
    ldr x2, =__irq_stack_top
    mov sp, x2
    bl hermes_fatal

    // Saved on the interrupted stack: x0-x18 and x29-x30 as a handler may clobber them, x19
    // to remember that stack, the exception return state, and the user stack pointer. The
    // exception took us to SP_EL1, which user mode can't change, and which on the way back
    // to user mode is left at the top of the thread's kernel stack.
    .equ TRAP_FRAME, 34 * 8
    .equ SLOT_X8, 64
    .equ SLOT_SP_EL0, 192
    .equ EC_SVC64, 0x15

    .macro SAVE_FRAME
    sub sp, sp, #TRAP_FRAME
    stp x0, x1, [sp, #0]
    stp x2, x3, [sp, #16]
    stp x4, x5, [sp, #32]
    stp x6, x7, [sp, #48]
    stp x8, x9, [sp, #64]
    stp x10, x11, [sp, #80]
    stp x12, x13, [sp, #96]
    stp x14, x15, [sp, #112]
    stp x16, x17, [sp, #128]
    stp x18, x19, [sp, #144]
    stp x29, x30, [sp, #160]
    mrs x0, elr_el1
    mrs x1, spsr_el1
    stp x0, x1, [sp, #176]
    mrs x0, sp_el0
    str x0, [sp, #SLOT_SP_EL0]
    .endm

__irq_entry:
    SAVE_FRAME
    mov x19, sp
    ldr x0, =__irq_stack_top
    mov sp, x0
    mov x0, xzr
    bl hermes_irq
    mov sp, x19
    bl hermes_irq_exit
    b __trap_return

__user_sync_entry:
    SAVE_FRAME
    mrs x0, esr_el1
    lsr x1, x0, #26
    cmp x1, #EC_SVC64
    b.eq 1f
    mrs x1, far_el1
    bl hermes_user_fault
    // It doesn't return here: this thread never runs again.
    brk #0
1:
    // A system call runs like any kernel code, preemptible on the thread's kernel stack.
    msr daifclr, #2
    ldr x0, [sp, #SLOT_X8]
    ldp x1, x2, [sp, #0]
    ldp x3, x4, [sp, #16]
    bl hermes_syscall
    msr daifset, #2
    str x0, [sp, #0]

__trap_return:
    ldr x0, [sp, #SLOT_SP_EL0]
    msr sp_el0, x0
    ldp x0, x1, [sp, #176]
    msr elr_el1, x0
    msr spsr_el1, x1
    ldp x0, x1, [sp, #0]
    ldp x2, x3, [sp, #16]
    ldp x4, x5, [sp, #32]
    ldp x6, x7, [sp, #48]
    ldp x8, x9, [sp, #64]
    ldp x10, x11, [sp, #80]
    ldp x12, x13, [sp, #96]
    ldp x14, x15, [sp, #112]
    ldp x16, x17, [sp, #128]
    ldp x18, x19, [sp, #144]
    ldp x29, x30, [sp, #160]
    add sp, sp, #TRAP_FRAME
    eret

    // hermes_switch(from: *mut Context, to: *const Context)
    // Its own section, so images without threads can drop it.
    .section .text.switch, "ax"
    .equ SWITCH_FRAME, 12 * 8
    .global hermes_switch
hermes_switch:
    sub sp, sp, #SWITCH_FRAME
    stp x19, x20, [sp, #0]
    stp x21, x22, [sp, #16]
    stp x23, x24, [sp, #32]
    stp x25, x26, [sp, #48]
    stp x27, x28, [sp, #64]
    stp x29, x30, [sp, #80]
    mov x9, sp
    str x9, [x0]
    ldr x9, [x1]
    mov sp, x9
    ldp x19, x20, [sp, #0]
    ldp x21, x22, [sp, #16]
    ldp x23, x24, [sp, #32]
    ldp x25, x26, [sp, #48]
    ldp x27, x28, [sp, #64]
    ldp x29, x30, [sp, #80]
    add sp, sp, #SWITCH_FRAME
    ret

    // First run of a thread: x19 holds its argument.
    .global __thread_start
__thread_start:
    mov x0, x19
    msr daifclr, #2
    bl hermes_thread_main
    .ltorg

    // Identity map: 1 GiB blocks. First gigabyte Device (MMIO), second Normal (RAM).
    .section .rodata.boot_tables, "a"
    .balign 4096
__boot_l1_table:
    .quad 0x0000000000000000 | (1 << 10) | (0 << 2) | 1
    .quad 0x0000000040000000 | (1 << 10) | (3 << 8) | (1 << 2) | 1
    .fill 510, 8, 0
    "#
);

const SEMIHOSTING_SYS_EXIT: u64 = 0x18;
const ADP_STOPPED_APPLICATION_EXIT: u64 = 0x20026;

unsafe extern "C" {
    static __vectors: u8;
    fn __thread_start();
    fn hermes_switch(from: *mut Context, to: *const Context);
}

const SWITCH_REGS: usize = 12;
const X19: usize = 0;
const X30: usize = 11;
const DAIF_I: u64 = 1 << 7;

const PSCI_SYSTEM_OFF: u64 = 0x8400_0008;
const PSCI_SYSTEM_RESET: u64 = 0x8400_0009;

/// Asks the firmware. On QEMU's `virt` without EL2 or EL3, QEMU itself answers `hvc` as PSCI.
fn psci_call(function: u64) {
    // SAFETY: a firmware call. These functions take no arguments, and only return on failure.
    unsafe {
        asm!("hvc #0", inlateout("x0") function => _, lateout("x1") _, lateout("x2") _, lateout("x3") _);
    }
}

pub struct Cpu;

// SAFETY: the assembly above follows the contract described on each trait method.
unsafe impl Arch for Cpu {
    type IrqKey = u64;

    fn init() {
        // SAFETY: installs the 2 KiB-aligned vector table above.
        unsafe { asm!("msr vbar_el1, {}", "isb", in(reg) &raw const __vectors) };
    }

    fn irq_lock() -> u64 {
        let daif: u64;
        // Not `nomem`: this has to be a barrier to the compiler as well, or memory the lock protects
        // could be accessed outside it, and values cached across a wait for an interrupt to change them.
        // SAFETY: reads and sets only the IRQ mask.
        unsafe { asm!("mrs {}, daif", "msr daifset, #2", out(reg) daif, options(nostack)) };
        daif
    }

    fn irq_unlock(key: u64) {
        if key & DAIF_I == 0 {
            Self::irq_enable();
        }
    }

    fn irq_enable() {
        // Not `nomem`: this has to be a barrier to the compiler as well, or memory the lock protects
        // could be accessed outside it, and values cached across a wait for an interrupt to change them.
        // SAFETY: clears only the IRQ mask.
        unsafe { asm!("msr daifclr, #2", options(nostack)) };
    }

    fn init_context(stack_top: *mut u8, arg: usize) -> Context {
        let sp = (stack_top as usize & !15) - SWITCH_REGS * size_of::<usize>();
        let frame = sp as *mut usize;
        // SAFETY: the caller owns the stack, and the frame fits below its top.
        unsafe {
            frame.write_bytes(0, SWITCH_REGS);
            frame.add(X19).write(arg);
            frame.add(X30).write(__thread_start as *const () as usize);
        }
        Context { sp }
    }

    unsafe fn enter_user(pc: usize, arg: usize, user_sp: usize, kernel_sp: usize) -> ! {
        // SAFETY: eret goes to `pc` at EL0t with interrupts on, per the zero SPSR, and from
        // there on exceptions use SP_EL1, set here. Nothing of the kernel's stays in a register.
        unsafe {
            asm!(
                "msr daifset, #2",
                "msr sp_el0, {user_sp}",
                "msr elr_el1, {pc}",
                "msr spsr_el1, xzr",
                "mov sp, {kernel_sp}",
                "mov x1, xzr", "mov x2, xzr", "mov x3, xzr", "mov x4, xzr", "mov x5, xzr",
                "mov x6, xzr", "mov x7, xzr", "mov x8, xzr", "mov x9, xzr", "mov x10, xzr",
                "mov x11, xzr", "mov x12, xzr", "mov x13, xzr", "mov x14, xzr", "mov x15, xzr",
                "mov x16, xzr", "mov x17, xzr", "mov x18, xzr", "mov x19, xzr", "mov x20, xzr",
                "mov x21, xzr", "mov x22, xzr", "mov x23, xzr", "mov x24, xzr", "mov x25, xzr",
                "mov x26, xzr", "mov x27, xzr", "mov x28, xzr", "mov x29, xzr", "mov x30, xzr",
                "eret",
                pc = in(reg) pc,
                user_sp = in(reg) user_sp,
                kernel_sp = in(reg) kernel_sp,
                in("x0") arg,
                options(noreturn),
            )
        }
    }

    /// Nothing to do: SP_EL1 belongs to the thread, and the switch swaps it.
    fn set_kernel_stack(_kernel_sp: usize) {}

    fn sync_icache(start: usize, size: usize) {
        const LINE: usize = 64;
        let end = start + size;
        let mut at = start & !(LINE - 1);
        while at < end {
            // SAFETY: cache maintenance on memory the kernel just wrote.
            unsafe { asm!("dc cvau, {0}", "ic ivau, {0}", in(reg) at, options(nostack)) };
            at += LINE;
        }
        // SAFETY: only orders the above.
        unsafe { asm!("dsb ish", "isb", options(nostack)) };
    }

    fn probe_privileged_operation() {
        // SAFETY: only reads a register, or traps.
        unsafe { asm!("mrs {}, sctlr_el1", out(reg) _, options(nomem, nostack)) };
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
        // SAFETY: wfi wakes on a pending interrupt even with IRQs masked, so one that
        // arrived before this point isn't lost.
        unsafe { asm!("wfi", options(nostack)) };
    }

    fn cycle_count() -> u64 {
        let count: u64;
        // SAFETY: reads a read-only counter.
        unsafe { asm!("mrs {}, cntpct_el0", out(reg) count, options(nomem, nostack)) };
        count
    }

    fn exit(code: ExitCode) -> ! {
        let subcode = match code {
            ExitCode::Success => 0,
            ExitCode::Failure => 1,
        };
        let block: [u64; 2] = [ADP_STOPPED_APPLICATION_EXIT, subcode];
        // SAFETY: semihosting call; the host reads `block` and stops the machine.
        unsafe {
            asm!(
                "hlt #0xf000",
                in("x0") SEMIHOSTING_SYS_EXIT,
                in("x1") block.as_ptr(),
            );
        }
        loop {
            // SAFETY: wfi has no memory effects.
            unsafe { asm!("wfi") };
        }
    }

    /// PSCI has a warm reset as an optional extra, and QEMU doesn't implement that, so the two
    /// kinds are the same here.
    fn reset(_kind: ResetKind) -> ! {
        psci_call(PSCI_SYSTEM_RESET);
        // PSCI doesn't return from this if it's there at all.
        Self::exit(ExitCode::Failure)
    }

    fn power_off() -> ! {
        psci_call(PSCI_SYSTEM_OFF);
        Self::exit(ExitCode::Failure)
    }

    fn probe_regs_survive_preemption(seed: usize, iterations: usize) -> bool {
        let ok: usize;
        // SAFETY: x18 and x19 are off limits to asm operands, so x19 is saved by hand
        // along with x29 and x30. x18 is left out of the probe. Everything else used
        // is declared as a clobber.
        unsafe {
            asm!(
                "stp x19, x29, [sp, #-32]!",
                "str x30, [sp, #16]",
                "add x1, x16, #1",
                "add x2, x16, #2",
                "add x3, x16, #3",
                "add x4, x16, #4",
                "add x5, x16, #5",
                "add x6, x16, #6",
                "add x7, x16, #7",
                "add x8, x16, #8",
                "add x9, x16, #9",
                "add x10, x16, #10",
                "add x11, x16, #11",
                "add x12, x16, #12",
                "add x13, x16, #13",
                "add x14, x16, #14",
                "add x15, x16, #15",
                "add x19, x16, #19",
                "add x20, x16, #20",
                "add x21, x16, #21",
                "add x22, x16, #22",
                "add x23, x16, #23",
                "add x24, x16, #24",
                "add x25, x16, #25",
                "add x26, x16, #26",
                "add x27, x16, #27",
                "add x28, x16, #28",
                "add x29, x16, #29",
                "add x30, x16, #30",
                "2:",
                "sub x0, x1, #1", "cmp x0, x16", "b.ne 3f",
                "sub x0, x2, #2", "cmp x0, x16", "b.ne 3f",
                "sub x0, x3, #3", "cmp x0, x16", "b.ne 3f",
                "sub x0, x4, #4", "cmp x0, x16", "b.ne 3f",
                "sub x0, x5, #5", "cmp x0, x16", "b.ne 3f",
                "sub x0, x6, #6", "cmp x0, x16", "b.ne 3f",
                "sub x0, x7, #7", "cmp x0, x16", "b.ne 3f",
                "sub x0, x8, #8", "cmp x0, x16", "b.ne 3f",
                "sub x0, x9, #9", "cmp x0, x16", "b.ne 3f",
                "sub x0, x10, #10", "cmp x0, x16", "b.ne 3f",
                "sub x0, x11, #11", "cmp x0, x16", "b.ne 3f",
                "sub x0, x12, #12", "cmp x0, x16", "b.ne 3f",
                "sub x0, x13, #13", "cmp x0, x16", "b.ne 3f",
                "sub x0, x14, #14", "cmp x0, x16", "b.ne 3f",
                "sub x0, x15, #15", "cmp x0, x16", "b.ne 3f",
                "sub x0, x19, #19", "cmp x0, x16", "b.ne 3f",
                "sub x0, x20, #20", "cmp x0, x16", "b.ne 3f",
                "sub x0, x21, #21", "cmp x0, x16", "b.ne 3f",
                "sub x0, x22, #22", "cmp x0, x16", "b.ne 3f",
                "sub x0, x23, #23", "cmp x0, x16", "b.ne 3f",
                "sub x0, x24, #24", "cmp x0, x16", "b.ne 3f",
                "sub x0, x25, #25", "cmp x0, x16", "b.ne 3f",
                "sub x0, x26, #26", "cmp x0, x16", "b.ne 3f",
                "sub x0, x27, #27", "cmp x0, x16", "b.ne 3f",
                "sub x0, x28, #28", "cmp x0, x16", "b.ne 3f",
                "sub x0, x29, #29", "cmp x0, x16", "b.ne 3f",
                "sub x0, x30, #30", "cmp x0, x16", "b.ne 3f",
                "subs x17, x17, #1",
                "b.ne 2b",
                "mov x0, #1",
                "b 4f",
                "3:",
                "mov x0, #0",
                "4:",
                "ldr x30, [sp, #16]",
                "ldp x19, x29, [sp], #32",
                inout("x16") seed => _,
                inout("x17") iterations => _,
                out("x0") ok,
                out("x1") _, out("x2") _, out("x3") _, out("x4") _, out("x5") _, out("x6") _, out("x7") _,
                out("x8") _, out("x9") _, out("x10") _, out("x11") _, out("x12") _, out("x13") _, out("x14") _,
                out("x15") _, out("x20") _, out("x21") _, out("x22") _, out("x23") _, out("x24") _,
                out("x25") _, out("x26") _, out("x27") _, out("x28") _,
            );
        }
        ok != 0
    }

    fn probe_clobber_caller_saved() {
        // SAFETY: every register written is declared as clobbered.
        unsafe {
            asm!(
                "mov x0, #-1",
                "mov x1, #-1",
                "mov x2, #-1",
                "mov x3, #-1",
                "mov x4, #-1",
                "mov x5, #-1",
                "mov x6, #-1",
                "mov x7, #-1",
                "mov x8, #-1",
                "mov x9, #-1",
                "mov x10, #-1",
                "mov x11, #-1",
                "mov x12, #-1",
                "mov x13, #-1",
                "mov x14, #-1",
                "mov x15, #-1",
                "mov x16, #-1",
                "mov x17, #-1",
                out("x0") _, out("x1") _, out("x2") _, out("x3") _, out("x4") _, out("x5") _, out("x6") _, out("x7") _, out("x8") _, out("x9") _, out("x10") _, out("x11") _, out("x12") _, out("x13") _, out("x14") _, out("x15") _, out("x16") _, out("x17") _,
            );
        }
    }

    fn probe_regs_survive_switch(seed: usize, f: extern "C" fn()) -> bool {
        let ok: usize;
        // SAFETY: as in probe_regs_survive_preemption; `f` follows the C ABI, so it
        // must preserve exactly what this checks.
        unsafe {
            asm!(
                "stp x19, x29, [sp, #-32]!",
                "str x30, [sp, #16]",
                "mov x19, x1",
                "add x20, x19, #20",
                "add x21, x19, #21",
                "add x22, x19, #22",
                "add x23, x19, #23",
                "add x24, x19, #24",
                "add x25, x19, #25",
                "add x26, x19, #26",
                "add x27, x19, #27",
                "add x28, x19, #28",
                "add x29, x19, #29",
                "blr x2",
                "mov x0, #0",
                "sub x9, x20, #20", "cmp x9, x19", "b.ne 3f",
                "sub x9, x21, #21", "cmp x9, x19", "b.ne 3f",
                "sub x9, x22, #22", "cmp x9, x19", "b.ne 3f",
                "sub x9, x23, #23", "cmp x9, x19", "b.ne 3f",
                "sub x9, x24, #24", "cmp x9, x19", "b.ne 3f",
                "sub x9, x25, #25", "cmp x9, x19", "b.ne 3f",
                "sub x9, x26, #26", "cmp x9, x19", "b.ne 3f",
                "sub x9, x27, #27", "cmp x9, x19", "b.ne 3f",
                "sub x9, x28, #28", "cmp x9, x19", "b.ne 3f",
                "sub x9, x29, #29", "cmp x9, x19", "b.ne 3f",
                "mov x0, #1",
                "3:",
                "ldr x30, [sp, #16]",
                "ldp x19, x29, [sp], #32",
                inout("x1") seed => _,
                inout("x2") f => _,
                out("x0") ok,
                out("x3") _, out("x4") _, out("x5") _, out("x6") _, out("x7") _,
                out("x8") _, out("x9") _, out("x10") _, out("x11") _, out("x12") _, out("x13") _, out("x14") _,
                out("x15") _, out("x16") _, out("x17") _, out("x20") _, out("x21") _, out("x22") _, out("x23") _,
                out("x24") _, out("x25") _, out("x26") _, out("x27") _, out("x28") _,
            );
        }
        ok != 0
    }
}
