//! What the A and R profiles have in common: Arm state, banked modes, vectors and context switching.
//! Each has a module of its own for how it boots and how it's reset.
//!
//! The kernel and its threads run in SVC mode, with `sp_svc` as the thread's stack, so that this works
//! like the AArch64 port. Taking an interrupt moves straight onto the interrupted thread's SVC stack,
//! with `srs`, so IRQ mode's own stack is never used. Then the handler runs on the interrupt stack,
//! still in SVC mode, and any switch happens back on the thread's stack as the interrupt ends. A user
//! thread runs in USR mode with its own `sp_usr`, and `sp_svc` left at the top of its kernel stack.
//! `sp_usr` and `lr_usr` are one pair of registers among all threads, so each trap saves them.
//!
//! Undefined instructions and aborts never return. They end the thread, or the image, so what they
//! interrupted doesn't matter, and their modes have no stack either.

use core::arch::{asm, global_asm};
use hermes_arch_api::{Arch, Context, ExitCode, ResetKind, hermes_pick_switch};

pub(crate) const SEMIHOSTING_SYS_EXIT: u32 = 0x18;
pub(crate) const ADP_STOPPED_APPLICATION_EXIT: u32 = 0x20026;
pub(crate) const ADP_STOPPED_RUN_TIME_ERROR: u32 = 0x20023;

// Floating point state, only with a floating point ABI. Eagerly: what's caller-saved goes in every
// trap frame, for a handler or a system call may use it, and what's callee-saved at a switch, so
// each thread has its own. This is built only for CPUs with all 32 double registers, of which Rust's
// code uses only the first 16: the others could still be a thread's own, by way of assembly.
#[cfg(target_abi = "eabihf")]
global_asm!(
    r#"
    .fpu neon
    .equ FP_TRAP_FRAME, 8 + 8 * 8 + 16 * 8
    .equ FP_SWITCH_FRAME, 8 * 8

    .macro SAVE_FP_TRAP
    vmrs r4, fpscr
    push {{r4, r5}}
    vpush {{d16-d31}}
    vpush {{d0-d7}}
    .endm

    .macro RESTORE_FP_TRAP
    vpop {{d0-d7}}
    vpop {{d16-d31}}
    pop {{r4, r5}}
    vmsr fpscr, r4
    .endm

    .macro SAVE_FP_SWITCH
    vpush {{d8-d15}}
    .endm

    .macro RESTORE_FP_SWITCH
    vpop {{d8-d15}}
    .endm

    .macro READ_FPSCR reg
    vmrs \reg, fpscr
    .endm

    .macro WRITE_FPSCR reg
    vmsr fpscr, \reg
    .endm

    // Nothing of one thread may reach another that starts in user mode. r2 is free.
    .macro CLEAR_FP
    mov r2, #0
    vmsr fpscr, r2
    .irp n, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31
    vmov d\n, r2, r2
    .endr
    .endm
    "#
);

#[cfg(not(target_abi = "eabihf"))]
global_asm!(
    r#"
    .equ FP_TRAP_FRAME, 0
    .equ FP_SWITCH_FRAME, 0
    .macro SAVE_FP_TRAP
    .endm
    .macro RESTORE_FP_TRAP
    .endm
    .macro SAVE_FP_SWITCH
    .endm
    .macro RESTORE_FP_SWITCH
    .endm
    .macro READ_FPSCR reg
    .endm
    .macro WRITE_FPSCR reg
    .endm
    .macro CLEAR_FP
    .endm
    "#
);

global_asm!(
    r#"
    .arm
    .equ MODE_USR, 0x10
    .equ MODE_SVC, 0x13
    .equ HERMES_SMP, {smp}
    .equ HERMES_NESTED, {nested}
    .equ ISR_STACK_SIZE, {isr_stack_size}

    // Sets the stack pointer to the top of this CPU's interrupt stack. Changes the two it's given.
    .macro IRQ_STACK_TOP a, b
    .if HERMES_SMP
    mrc p15, 0, \a, c0, c0, 5
    and \a, \a, #0xff
    add \a, \a, #1
    ldr \b, =ISR_STACK_SIZE
    mul \a, \a, \b
    ldr \b, =__smp_irq_stacks
    add sp, \a, \b
    .else
    ldr sp, =__irq_stack_top
    .endif
    .endm
    .equ MODE_MASK, 0x1f
    .equ CPSR_THUMB, 1 << 5
    // User mode has interrupts on, and can't do anything about the rest being off.
    .equ CPSR_USER, MODE_USR | (1 << 8) | (1 << 6)

    // Why a fault happened, with what the hardware adds, for hermes_fatal and hermes_user_fault.
    .equ CAUSE_UNDEFINED, 1 << 28
    .equ CAUSE_PREFETCH_ABORT, 3 << 28
    .equ CAUSE_DATA_ABORT, 4 << 28
    .equ CAUSE_OTHER, 5 << 28

    .macro SAVE_FRAME
    push {{r0-r5, r12, lr}}
    stmdb sp, {{sp, lr}}^
    sub sp, sp, #8
    SAVE_FP_TRAP
    .endm

    // A call from here needs the stack aligned.
    .macro CALL_ALIGNED target
    and r5, sp, #4
    sub sp, sp, r5
    bl \target
    add sp, sp, r5
    .endm

    // Whether a fault is what the stack pointer has hit, or it's about to, on a guard page. Nothing
    // can be saved there, so if so it's the end, with the mode's scrap of stack for just this.
    .macro CHECK_STACK_GUARD crn, op2
    stmia sp, {{r0, r1, r2}}
    mrs r2, spsr
    and r2, r2, #MODE_MASK
    cmp r2, #MODE_USR
    beq 1f
    mrc p15, 0, r0, \crn, c0, \op2
    cps #MODE_SVC
    mov r1, sp
    cps #MODE_ABT
    // Anywhere near it, as `srs` and `push` fault with the stack pointer not yet moved, and with
    // nothing that can be near a stack but the stack: a guard page keeps mappings apart.
    rsb r0, r0, r1
    add r0, r0, #4096
    cmp r0, #8192
    bhs 1f
    mov r1, lr
    ldr r0, =CAUSE_DATA_ABORT
    b __fatal
1:  ldmia sp, {{r0, r1, r2}}
    .endm

    .section .text.trap, "ax"
    .balign 32
    .global __vectors
__vectors:
    b __other_entry             // reset, never taken through this table
    b __undefined_entry
    b __svc_entry
    b __prefetch_abort_entry
    b __data_abort_entry
    b __other_entry             // only for EL2
    b __irq_entry
    b __other_entry             // FIQ, which nothing uses and stays masked

__other_entry:
    ldr r0, =CAUSE_OTHER
    mov r1, lr
    b __fatal

__undefined_entry:
    mrs r2, spsr
    tst r2, #CPSR_THUMB
    subeq r1, lr, #4
    subne r1, lr, #2
    ldr r0, =CAUSE_UNDEFINED
    b __fault

    .equ HERMES_MM, {mm}
    .equ HERMES_PAGING, {paging}
    .equ MODE_ABT, 0x17

    .equ HERMES_GDBSTUB, {gdbstub}

__prefetch_abort_entry:
    .if HERMES_GDBSTUB
    // A bkpt is a debug event by IFSR rather than a fault, and the stub's if it's the kernel's. Looked
    // at on ABT mode's scrap of stack, before anything else, as nothing else is wrong.
    stmia sp, {{r0, r1}}
    mrc p15, 0, r0, c5, c0, 1   // IFSR: FS is bits 10 and 3 to 0
    and r1, r0, #0xf
    and r0, r0, #0x400
    orr r0, r0, r1
    mrs r1, spsr
    and r1, r1, #MODE_MASK
    cmp r1, #MODE_USR
    moveq r0, #0
    cmp r0, #0x2                // a debug event
    ldmia sp, {{r0, r1}}
    beq __gdb_entry
    .endif
    .if HERMES_MM
    CHECK_STACK_GUARD c6, 2
    .endif
    .if HERMES_PAGING
    sub lr, lr, #4
    srsdb sp!, #MODE_SVC
    cps #MODE_SVC
    SAVE_FRAME
    mrc p15, 0, r0, c5, c0, 1   // IFSR
    orr r0, r0, #CAUSE_PREFETCH_ABORT
    mrc p15, 0, r1, c6, c0, 2   // IFAR
    b __page_fault
    .endif
    mrs r2, spsr
    mrc p15, 0, r0, c5, c0, 1   // IFSR
    orr r0, r0, #CAUSE_PREFETCH_ABORT
    mrc p15, 0, r1, c6, c0, 2   // IFAR
    b __fault

__data_abort_entry:
    .if HERMES_MM
    CHECK_STACK_GUARD c6, 0
    .endif
    .if HERMES_PAGING
    sub lr, lr, #8
    srsdb sp!, #MODE_SVC
    cps #MODE_SVC
    SAVE_FRAME
    mrc p15, 0, r0, c5, c0, 0   // DFSR
    orr r0, r0, #CAUSE_DATA_ABORT
    mrc p15, 0, r1, c6, c0, 0   // DFAR
    b __page_fault
    .endif
    mrs r2, spsr
    mrc p15, 0, r0, c5, c0, 0   // DFSR
    orr r0, r0, #CAUSE_DATA_ABORT
    mrc p15, 0, r1, c6, c0, 0   // DFAR
    // Falls through.

    // r0 and r1 are what to report, r2 the mode this came from. Interrupts are masked, as all
    // exceptions mask them, and this is the end of whatever was running, so nothing need be saved.
__fault:
    and r2, r2, #MODE_MASK
    cmp r2, #MODE_USR
    bne __fatal
    // Its kernel stack is empty while it's in user mode. It may be the only one left to trust.
    cps #MODE_SVC
    bl hermes_user_fault
    // It doesn't return here: this thread never runs again.
    udf #0

__fatal:
    // Any stack could be the problem.
    cps #MODE_SVC
    IRQ_STACK_TOP r2, r3
    bl hermes_fatal

    .if HERMES_PAGING
    // Like an interrupt, as it can go on to block, and then carry on as if it hadn't happened. With
    // what was asked and of where in r0 and r1, for hermes_user_fault and hermes_fatal if it's neither.
__page_fault:
    push {{r0, r1}}
    add r2, sp, #(8 + 40 + FP_TRAP_FRAME + 4)
    ldr r2, [r2]
    CALL_ALIGNED hermes_arch_page_fault
    cmp r0, #0
    pop {{r0, r1}}
    bne __trap_return
    add r2, sp, #(40 + FP_TRAP_FRAME + 4)
    ldr r2, [r2]
    and r2, r2, #MODE_MASK
    cmp r2, #MODE_USR
    bne __fatal
    bl hermes_user_fault
    // It doesn't return here: this thread never runs again.
    udf #0
    .endif

    .if HERMES_GDBSTUB
    // On the stack it came from, as `srs` leaves PC and CPSR: r0 to r12, then SP and LR as they were,
    // then those two, which is GDB's order. GDB may change any; SP stays where it is. A soft-float
    // image's stub uses no FP register, and a hard-float one's may, so they're kept as for a trap.
__gdb_entry:
    sub lr, lr, #4
    srsdb sp!, #MODE_SVC
    cps #MODE_SVC
    sub sp, sp, #8
    push {{r0-r12}}
    add r0, sp, #68
    str r0, [sp, #52]
    str lr, [sp, #56]
    mov r6, sp
    SAVE_FP_TRAP
    mov r0, r6
    CALL_ALIGNED hermes_gdbstub_trap
    sub sp, r6, #FP_TRAP_FRAME
    RESTORE_FP_TRAP
    ldr lr, [sp, #56]
    pop {{r0-r12}}
    add sp, sp, #8
    rfeia sp!
    .endif

    // Saved on the thread's kernel stack, or its only stack if it's a kernel thread: all that a
    // handler may clobber, r4 and r5 to use here, the exception return state, and user mode's banked
    // pair. With an even number of words, this leaves the stack as well aligned as it found it. A
    // thread in the kernel can be interrupted with the stack only 4-aligned, between calls.
    .equ TRAP_FRAME_GP, 10 * 4
    .equ SLOT_R0, 8 + FP_TRAP_FRAME


__irq_entry:
    sub lr, lr, #4
    srsdb sp!, #MODE_SVC
    cps #MODE_SVC
    SAVE_FRAME
    mov r4, sp
    IRQ_STACK_TOP r0, r1
    .if HERMES_NESTED
    // A handler that's let this in is on the interrupt stack already, in SVC mode, and goes on from
    // where it is: its lr_svc is in the frame, and IRQ mode's own registers are free again once `srs`
    // has been. The frame's on this CPU's stack if it's below the top by less than the stack's size.
    sub r0, sp, r4
    ldr r1, =ISR_STACK_SIZE
    cmp r0, r1
    movlo sp, r4
    mov r0, #0
    CALL_ALIGNED hermes_irq
    .else
    mov r0, #0
    bl hermes_irq
    .endif
    mov sp, r4
    CALL_ALIGNED hermes_irq_exit
    // Falls through.

__trap_return:
    // Nothing may mistake a reservation from before all this for its own.
    clrex
    RESTORE_FP_TRAP
    ldmia sp, {{sp, lr}}^
    add sp, sp, #8
    pop {{r0-r5, r12, lr}}
    rfeia sp!

    // From user mode only: the kernel never makes one, and it would have lost lr. Semihosting's call
    // never gets here on QEMU, which takes it first. A call runs like any kernel code, preemptible on
    // the thread's kernel stack, and the number is in r12.
__svc_entry:
    srsdb sp!, #MODE_SVC
    SAVE_FRAME
    mrs r4, spsr
    and r4, r4, #MODE_MASK
    cmp r4, #MODE_USR
    movne r1, lr
    ldrne r0, =CAUSE_OTHER
    bne __fatal
    cpsie i
    and r5, sp, #4
    sub sp, sp, r5
    sub sp, sp, #8
    str r3, [sp]
    mov r3, r2
    mov r2, r1
    mov r1, r0
    mov r0, r12
    bl hermes_syscall
    add sp, sp, #8
    add sp, sp, r5
    cpsid i
    str r0, [sp, #SLOT_R0]
    b __trap_return

    // __enter_user(pc, arg, user_sp, kernel_sp)
__enter_user:
    cpsid i
    cps #0x1f                   // SYS mode, whose sp and lr are user mode's
    mov sp, r2
    mov lr, #0
    cps #MODE_SVC
    mov sp, r3
    ldr r4, =CPSR_USER
    tst r0, #1
    orrne r4, r4, #CPSR_THUMB
    msr spsr_cxsf, r4
    bic lr, r0, #1
    mov r0, r1
    CLEAR_FP
    mov r1, #0
    mov r2, #0
    mov r3, #0
    mov r4, #0
    mov r5, #0
    mov r6, #0
    mov r7, #0
    mov r8, #0
    mov r9, #0
    mov r10, #0
    mov r11, #0
    mov r12, #0
    movs pc, lr

    .ltorg

    // hermes_switch(from: *mut Context, to: *const Context)
    // Its own section, so images without threads can drop it. r3 is there for the alignment, and
    // for FPSCR, which belongs to the thread as a whole.
    .section .text.switch, "ax"
    .global hermes_switch
hermes_switch:
    READ_FPSCR r3
    push {{r3-r11, lr}}
    SAVE_FP_SWITCH
    str sp, [r0]
    ldr sp, [r1]
    clrex
    RESTORE_FP_SWITCH
    pop {{r3-r11, lr}}
    WRITE_FPSCR r3
    bx lr

    // First run of a thread: r4 holds its argument.
    .global __thread_start
__thread_start:
    mov r0, r4
    cpsie i
    bl hermes_thread_main
    "#,
    mm = const cfg!(CONFIG_MM) as u32,
    gdbstub = const cfg!(CONFIG_GDBSTUB) as u32,
    paging = const cfg!(CONFIG_DEMAND_PAGING) as u32,
    smp = const cfg!(CONFIG_SMP) as u32,
    nested = const cfg!(CONFIG_NESTED_INTERRUPTS) as u32,
    isr_stack_size = const hermes_config::ISR_STACK_SIZE,
);

/// Every CPU's interrupt stack, by number, each one growing down from the end of its part.
#[cfg(CONFIG_SMP)]
#[repr(C, align(16))]
struct IrqStacks([[u8; hermes_config::ISR_STACK_SIZE as usize]; hermes_config::MP_MAX_NUM_CPUS as usize]);

// SAFETY: for the assembly: each part is only used by one CPU, with interrupts masked.
#[cfg(CONFIG_SMP)]
#[unsafe(no_mangle)]
static mut __smp_irq_stacks: IrqStacks =
    IrqStacks([[0; hermes_config::ISR_STACK_SIZE as usize]; hermes_config::MP_MAX_NUM_CPUS as usize]);

/// For when ABT mode has to look at a fault before there's anywhere safe to save anything. Each CPU
/// has its own, as two can be taking a fault at once: with one between them, each would get back
/// the other's registers.
#[cfg(any(CONFIG_MM, CONFIG_GDBSTUB))]
static mut ABORT_SCRATCH: [[u32; 4]; hermes_config::MP_MAX_NUM_CPUS as usize] =
    [[0; 4]; hermes_config::MP_MAX_NUM_CPUS as usize];

/// Works out what a fault was, and sends those that page tables could have caused to the kernel.
#[cfg(CONFIG_DEMAND_PAGING)]
#[unsafe(no_mangle)]
extern "C" fn hermes_arch_page_fault(cause: usize, address: usize, cpsr: usize) -> usize {
    use hermes_arch_api::{FAULT_EXECUTE, FAULT_INTERRUPTS_ON, FAULT_USER, FAULT_WRITE, hermes_page_fault};
    const CAUSE_PREFETCH: usize = 3 << 28;
    const CAUSE_MASK: usize = 0xf << 28;
    const STATUS_HIGH: usize = 1 << 10;
    const WRITE_NOT_READ: usize = 1 << 11;
    const CACHE_MAINTENANCE: usize = 1 << 13;
    const SECTION_TRANSLATION: usize = 0b00101;
    const PAGE_TRANSLATION: usize = 0b00111;
    const SECTION_PERMISSION: usize = 0b01101;
    const PAGE_PERMISSION: usize = 0b01111;
    const MODE_MASK: usize = 0x1f;
    const MODE_USR: usize = 0x10;
    let status = cause & 0xf | if cause & STATUS_HIGH != 0 { 1 << 4 } else { 0 };
    if !matches!(
        status,
        SECTION_TRANSLATION | PAGE_TRANSLATION | SECTION_PERMISSION | PAGE_PERMISSION
    ) {
        return 0;
    }
    let mut flags = 0;
    if cause & CAUSE_MASK == CAUSE_PREFETCH {
        flags |= FAULT_EXECUTE;
    } else if cause & WRITE_NOT_READ != 0 && cause & CACHE_MAINTENANCE == 0 {
        flags |= FAULT_WRITE;
    }
    if cpsr & MODE_MASK == MODE_USR {
        flags |= FAULT_USER;
    }
    if cpsr as u32 & CPSR_I == 0 {
        flags |= FAULT_INTERRUPTS_ON;
    }
    // SAFETY: the trap path saved everything, so this is thread level on this thread's stack.
    usize::from(unsafe { hermes_page_fault(address, flags) })
}

unsafe extern "C" {
    static __vectors: u8;
    fn __thread_start();
    fn hermes_switch(from: *mut Context, to: *const Context);
    fn __enter_user(pc: usize, arg: usize, user_sp: usize, kernel_sp: usize) -> !;
}

/// d8-d15, as words.
#[cfg(target_abi = "eabihf")]
const SWITCH_FP_WORDS: usize = 16;
#[cfg(not(target_abi = "eabihf"))]
const SWITCH_FP_WORDS: usize = 0;
/// FPSCR or nothing, r4-r11, and lr.
const SWITCH_WORDS: usize = SWITCH_FP_WORDS + 10;
const SWITCH_R4: usize = SWITCH_FP_WORDS + 1;
const SWITCH_LR: usize = SWITCH_FP_WORDS + 9;

const CPSR_I: u32 = 1 << 7;

pub struct Cpu;

// SAFETY: the assembly above follows the contract described on each trait method.
unsafe impl Arch for Cpu {
    type IrqKey = u32;

    #[cfg(CONFIG_SMP)]
    #[inline(always)]
    fn cpu_id() -> usize {
        let mpidr: u32;
        // SAFETY: reads MPIDR, which says the same thing for as long as this CPU exists.
        unsafe { asm!("mrc p15, 0, {}, c0, c0, 5", out(reg) mpidr, options(nomem, nostack, preserves_flags)) };
        (mpidr & 0xff) as usize
    }

    #[cfg(CONFIG_SMP)]
    fn start_cpu(cpu: usize, stack_top: *mut u8) -> bool {
        unsafe extern "C" {
            fn __secondary_start();
        }
        // SAFETY: `__secondary_start` is where the port has a CPU start, with its stack in r0, which is
        // the kernel's boot stack for that CPU alone.
        unsafe { super::cortex_a::psci_cpu_on(cpu, __secondary_start as *const () as usize, stack_top as usize & !15) }
    }

    #[cfg(CONFIG_SMP)]
    fn init_secondary() {
        Self::init();
    }

    fn init() {
        // SAFETY: installs the 32-byte-aligned vector table above, and sets up the rest of the CPU
        // the way it's meant to be from now on.
        unsafe {
            asm!("mcr p15, 0, {}, c12, c0, 0", "isb", in(reg) &raw const __vectors);
            #[cfg(any(CONFIG_MM, CONFIG_GDBSTUB))]
            asm!(
                "cps #0x17",
                "mov sp, {}",
                "cps #0x13",
                in(reg) (&raw mut ABORT_SCRATCH).cast::<[u32; 4]>().add(Self::cpu_id()),
            );
            #[cfg(target_abi = "eabihf")]
            asm!(
                // CPACR: full access to CP10 and CP11, and FPEXC.EN.
                "mrc p15, 0, {0}, c1, c0, 2",
                "orr {0}, {0}, #(0xf << 20)",
                "mcr p15, 0, {0}, c1, c0, 2",
                "isb",
                "mov {0}, #(1 << 30)",
                "vmsr fpexc, {0}",
                out(reg) _,
            );
        }
    }

    fn irq_lock() -> u32 {
        let cpsr: u32;
        // Not `nomem`: this has to be a barrier to the compiler as well, or memory the lock protects
        // could be accessed outside it, and values cached across a wait for an interrupt to change them.
        // SAFETY: reads CPSR and masks IRQs.
        unsafe { asm!("mrs {}, cpsr", "cpsid i", out(reg) cpsr, options(nostack)) };
        cpsr
    }

    fn irq_unlock(key: u32) {
        if key & CPSR_I == 0 {
            Self::irq_enable();
        }
    }

    fn irq_enable() {
        // Not `nomem`, for the same reason.
        // SAFETY: clears only the IRQ mask.
        unsafe { asm!("cpsie i", options(nostack)) };
    }

    fn init_context(stack_top: *mut u8, arg: usize) -> Context {
        let sp = (stack_top as usize & !7) - SWITCH_WORDS * size_of::<usize>();
        let frame = sp as *mut usize;
        // SAFETY: the caller owns the stack, and the frame fits below its top.
        unsafe {
            frame.write_bytes(0, SWITCH_WORDS);
            frame.add(SWITCH_R4).write(arg);
            frame.add(SWITCH_LR).write(__thread_start as *const () as usize);
        }
        Context { sp }
    }

    unsafe fn enter_user(pc: usize, arg: usize, user_sp: usize, kernel_sp: usize) -> ! {
        // SAFETY: goes to `pc` in USR mode with interrupts on, and from there on exceptions use the
        // SVC stack, set here. Nothing of the kernel's stays in a register.
        unsafe { __enter_user(pc, arg, user_sp, kernel_sp) }
    }

    /// Nothing to do: `sp_svc` belongs to the thread, and the switch swaps it.
    fn set_kernel_stack(_kernel_sp: usize) {}

    fn sync_icache(start: usize, size: usize) {
        crate::cache_ar::sync_icache(start, size);
    }

    fn probe_privileged_operation() {
        // SAFETY: only reads SCTLR, or traps.
        unsafe { asm!("mrc p15, 0, {}, c1, c0, 0", out(reg) _, options(nomem, nostack)) };
    }

    fn reschedule() {
        let mut pair = [core::ptr::null_mut(); 2];
        // SAFETY: interrupts are masked per this method's contract, and the kernel returns contexts
        // that outlive the switch.
        unsafe {
            if hermes_pick_switch(&mut pair) {
                hermes_switch(pair[0], pair[1]);
            }
        }
    }

    fn idle_wait() {
        // SAFETY: wfi wakes on a pending interrupt even with IRQs masked, so one that arrived before
        // this point isn't lost.
        unsafe { asm!("dsb", "wfi", options(nostack)) };
    }

    fn cycle_count() -> u64 {
        crate::machine::cycle_count()
    }

    fn exit(code: ExitCode) -> ! {
        // 32-bit semihosting takes only a reason, so failure maps to QEMU exit 1.
        let reason = match code {
            ExitCode::Success => ADP_STOPPED_APPLICATION_EXIT,
            ExitCode::Failure => ADP_STOPPED_RUN_TIME_ERROR,
        };
        // SAFETY: semihosting call, in the Arm state encoding; the host stops the machine.
        unsafe {
            asm!(
                "svc #0x123456",
                in("r0") SEMIHOSTING_SYS_EXIT,
                in("r1") reason,
            );
        }
        loop {
            // SAFETY: wfi has no memory effects.
            unsafe { asm!("wfi") };
        }
    }

    fn reset(kind: ResetKind) -> ! {
        crate::machine::reset(kind)
    }

    fn power_off() -> ! {
        crate::machine::power_off()
    }

    fn probe_regs_survive_preemption(seed: usize, iterations: usize) -> bool {
        let ok: usize;
        // SAFETY: r6 and r11 can't be asm operands here, and r7 mightn't be, so they're saved by hand.
        // Every register holds a pattern, so the loop counter lives on this thread's stack.
        // Everything else used is a declared clobber.
        unsafe {
            asm!(
                "push {{r0, r6, r7, r11, r12}}",
                "add r1, r8, #1",
                "add r2, r8, #2",
                "add r3, r8, #3",
                "add r4, r8, #4",
                "add r5, r8, #5",
                "add r6, r8, #6",
                "add r7, r8, #7",
                "add r9, r8, #9",
                "add r10, r8, #10",
                "add r11, r8, #11",
                "add r12, r8, #12",
                "add lr, r8, #14",
                "2:",
                "sub r0, r1, #1", "cmp r0, r8", "bne 3f",
                "sub r0, r2, #2", "cmp r0, r8", "bne 3f",
                "sub r0, r3, #3", "cmp r0, r8", "bne 3f",
                "sub r0, r4, #4", "cmp r0, r8", "bne 3f",
                "sub r0, r5, #5", "cmp r0, r8", "bne 3f",
                "sub r0, r6, #6", "cmp r0, r8", "bne 3f",
                "sub r0, r7, #7", "cmp r0, r8", "bne 3f",
                "sub r0, r9, #9", "cmp r0, r8", "bne 3f",
                "sub r0, r10, #10", "cmp r0, r8", "bne 3f",
                "sub r0, r11, #11", "cmp r0, r8", "bne 3f",
                "sub r0, r12, #12", "cmp r0, r8", "bne 3f",
                "sub r0, lr, #14", "cmp r0, r8", "bne 3f",
                "ldr r0, [sp]",
                "subs r0, r0, #1",
                "str r0, [sp]",
                "bne 2b",
                "mov r0, #1",
                "b 4f",
                "3:",
                "mov r0, #0",
                "4:",
                "add sp, sp, #4",
                "pop {{r6, r7, r11, r12}}",
                inout("r8") seed => _,
                inout("r0") iterations => ok,
                out("r1") _, out("r2") _, out("r3") _, out("r4") _, out("r5") _,
                out("r9") _, out("r10") _, out("lr") _,
            );
        }
        ok != 0
    }

    fn probe_clobber_caller_saved() {
        // SAFETY: every register written is declared as clobbered.
        unsafe {
            asm!(
                "mov r0, #-1",
                "mov r1, #-1",
                "mov r2, #-1",
                "mov r3, #-1",
                "mov r12, #-1",
                "mov lr, #-1",
                out("r0") _, out("r1") _, out("r2") _, out("r3") _, out("r12") _, out("lr") _,
            );
        }
        // SAFETY: as above. Rust's code doesn't use d16-d31, nor can it say so.
        #[cfg(target_abi = "eabihf")]
        unsafe {
            asm!(
                ".fpu neon",
                "mov {0}, #-1",
                "vmsr fpscr, {0}",
                "vmov d0, {0}, {0}", "vmov d1, {0}, {0}", "vmov d2, {0}, {0}", "vmov d3, {0}, {0}",
                "vmov d4, {0}, {0}", "vmov d5, {0}, {0}", "vmov d6, {0}, {0}", "vmov d7, {0}, {0}",
                "vmov d16, {0}, {0}", "vmov d17, {0}, {0}", "vmov d18, {0}, {0}", "vmov d19, {0}, {0}",
                "vmov d20, {0}, {0}", "vmov d21, {0}, {0}", "vmov d22, {0}, {0}", "vmov d23, {0}, {0}",
                "vmov d24, {0}, {0}", "vmov d25, {0}, {0}", "vmov d26, {0}, {0}", "vmov d27, {0}, {0}",
                "vmov d28, {0}, {0}", "vmov d29, {0}, {0}", "vmov d30, {0}, {0}", "vmov d31, {0}, {0}",
                out(reg) _,
                out("d0") _, out("d1") _, out("d2") _, out("d3") _, out("d4") _, out("d5") _, out("d6") _, out("d7") _,
            );
        }
    }

    fn probe_regs_survive_switch(seed: usize, f: extern "C" fn()) -> bool {
        let ok: usize;
        // SAFETY: as in probe_regs_survive_preemption; `f` follows the C ABI, so it must preserve
        // exactly what this checks.
        unsafe {
            asm!(
                "push {{r6, r7, r11, r12}}",
                "mov r4, r1",
                "add r5, r4, #5",
                "add r6, r4, #6",
                "add r7, r4, #7",
                "add r8, r4, #8",
                "add r9, r4, #9",
                "add r10, r4, #10",
                "add r11, r4, #11",
                "blx r2",
                "mov r0, #0",
                "sub r3, r5, #5", "cmp r3, r4", "bne 3f",
                "sub r3, r6, #6", "cmp r3, r4", "bne 3f",
                "sub r3, r7, #7", "cmp r3, r4", "bne 3f",
                "sub r3, r8, #8", "cmp r3, r4", "bne 3f",
                "sub r3, r9, #9", "cmp r3, r4", "bne 3f",
                "sub r3, r10, #10", "cmp r3, r4", "bne 3f",
                "sub r3, r11, #11", "cmp r3, r4", "bne 3f",
                "mov r0, #1",
                "3:",
                "pop {{r6, r7, r11, r12}}",
                inout("r1") seed => _,
                inout("r2") f => _,
                out("r0") ok,
                out("r3") _, out("r4") _, out("r5") _,
                out("r8") _, out("r9") _, out("r10") _, out("r12") _, out("lr") _,
            );
        }
        ok != 0
    }
}

/// What GDB's stub needs of this port: a `bkpt` in the kernel, a prefetch abort with IFSR's debug event,
/// stops in it with r0 to r15 and CPSR, and a step is by breakpoints, as QEMU has no mismatch breakpoint
/// for one: see `hermes_kcore::gdbstub::arm`. See §7.58 of the design.
#[cfg(CONFIG_GDBSTUB)]
pub mod gdb {
    use core::arch::asm;
    use hermes_arch_api::Arch;
    use hermes_kcore::gdbstub::Slot;
    use hermes_kcore::gdbstub::arm::{CPSR_THUMB, KIND_ARM, KIND_THUMB};

    /// r0 to r15, and CPSR.
    pub const FRAME_WORDS: usize = 17;
    pub const PC: usize = 15;
    const CPSR: usize = 16;
    /// GDB's numbers for Arm without a target description: r0 to r15, then f0 to f7 and FPS, of the
    /// FPA, which nothing has, then CPSR at 25. As Zephyr's, which fills the FPA's with `x`s too.
    pub const LAYOUT: &[Slot] = &[
        Slot::Word(0),
        Slot::Word(1),
        Slot::Word(2),
        Slot::Word(3),
        Slot::Word(4),
        Slot::Word(5),
        Slot::Word(6),
        Slot::Word(7),
        Slot::Word(8),
        Slot::Word(9),
        Slot::Word(10),
        Slot::Word(11),
        Slot::Word(12),
        Slot::Word(13),
        Slot::Word(14),
        Slot::Word(15),
        Slot::Absent(12),
        Slot::Absent(12),
        Slot::Absent(12),
        Slot::Absent(12),
        Slot::Absent(12),
        Slot::Absent(12),
        Slot::Absent(12),
        Slot::Absent(12),
        Slot::Absent(4),
        Slot::Word(CPSR),
    ];
    /// `bkpt #0`, GDB's, and `bkpt #1`, the one compiled in, which is gone on from.
    const BKPT_ARM: [u8; 4] = 0xe120_0070u32.to_le_bytes();
    const BKPT_COMPILED: u32 = 0xe120_0071;
    const BKPT_THUMB: [u8; 2] = 0xbe00u16.to_le_bytes();
    /// What GDB may change of CPSR: the flags, the Q bit and GE. Not the mode, the masks or the state.
    const GDB_FLAGS: u32 = 0xf80f_0000;
    const DOMAIN_0_MANAGER: u32 = 0b11;

    pub fn breakpoint_instruction(kind: usize) -> Option<&'static [u8]> {
        match kind {
            KIND_ARM => Some(&BKPT_ARM),
            // A 32-bit Thumb instruction's first half is enough.
            KIND_THUMB | 3 => Some(&BKPT_THUMB),
            _ => None,
        }
    }

    /// The breakpoint compiled in, to stop in the stub, which goes on after it.
    #[inline(always)]
    pub fn breakpoint() {
        // SAFETY: traps to the stub, which returns past it as it found everything.
        unsafe { asm!("bkpt #1", options(nomem, nostack)) };
    }

    /// A stop at the breakpoint compiled in goes on after it, as on x86: the PC GDB sees is past it.
    pub fn entered(frame: &mut [u32]) {
        if frame[CPSR] & CPSR_THUMB == 0 {
            // SAFETY: the PC is where the kernel was running, so mapped and readable.
            let insn = unsafe { (frame[PC] as *const u32).read_volatile() };
            if insn == BKPT_COMPILED {
                frame[PC] += 4;
            }
        }
    }

    /// Puts back what GDB mayn't change.
    pub fn leaving(frame: &mut [u32], before: &[u32]) {
        frame[CPSR] = frame[CPSR] & GDB_FLAGS | before[CPSR] & !GDB_FLAGS;
        frame[13] = before[13];
    }

    /// There's none QEMU has: its DBGBCR has no mismatch.
    pub fn hardware_step(_frame: &mut [u32], _on: bool) -> bool {
        false
    }

    pub fn next_pcs(frame: &[u32], mut read: impl FnMut(u32) -> Option<u32>) -> [Option<(usize, usize)>; 2] {
        let mut regs = [0; 16];
        regs.copy_from_slice(&frame[..16]);
        let pc = frame[PC];
        let Some(insn) = read(pc) else {
            return [None, None];
        };
        hermes_kcore::gdbstub::arm::next_pcs(pc, insn, &regs, frame[CPSR], read)
            .map(|next| next.map(|(address, kind)| (address as usize, kind)))
    }

    /// Writes `data`, which may be code the MMU has made read-only, by making domain 0, which every
    /// mapping is in, a manager's while it does, then makes it what the CPU fetches.
    ///
    /// # Safety
    /// With interrupts masked; `address` has to be RAM, mapped, and nothing running from it but what
    /// expects the change.
    pub unsafe fn write_code(address: usize, data: &[u8]) {
        let dacr: u32;
        // SAFETY: only domain 0's checks change, with interrupts masked, and back before anything else
        // runs.
        unsafe {
            asm!("mrc p15, 0, {}, c3, c0, 0", out(reg) dacr, options(nomem, nostack, preserves_flags));
            asm!("mcr p15, 0, {}, c3, c0, 0", "isb", in(reg) dacr | DOMAIN_0_MANAGER, options(nostack, preserves_flags));
            for (offset, byte) in data.iter().enumerate() {
                ((address + offset) as *mut u8).write_volatile(*byte);
            }
            asm!("mcr p15, 0, {}, c3, c0, 0", "isb", in(reg) dacr, options(nostack, preserves_flags));
        }
        super::Cpu::sync_icache(address, data.len());
    }
}
