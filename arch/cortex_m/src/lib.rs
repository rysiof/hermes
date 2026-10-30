//! Armv7-M port, on QEMU `mps2-an385`.
//!
//! Threads run on PSP and interrupts on MSP, which the hardware switches between by
//! itself. A context switch always happens in PendSV, the lowest-priority exception,
//! so it can't run until every interrupt has unwound.
#![no_std]

use core::arch::{asm, global_asm};
use hermes_arch_api::{Arch, Context, ExitCode, hermes_thread_main};

global_asm!(
    r#"
    .section .text.boot, "ax"
    .syntax unified
    .thumb
    .global __vectors
    .balign 256
__vectors:
    .word __stack_top
    .word _start
    .word __fault_entry         // NMI
    .word __fault_entry         // HardFault
    .word __fault_entry         // MemManage
    .word __fault_entry         // BusFault
    .word __fault_entry         // UsageFault
    .word 0
    .word 0
    .word 0
    .word 0
    .word __fault_entry         // SVCall
    .word __fault_entry         // DebugMonitor
    .word 0
    .word __pendsv_entry        // PendSV
    .word __irq_entry           // SysTick
    .rept 48
    .word __irq_entry
    .endr

    .thumb_func
    .global _start
_start:
    cpsid i
    // PendSV saves onto PSP even on the first switch, so give it somewhere to go.
    ldr r0, =__boot_psp_top
    msr psp, r0
    // Copy .data from flash to RAM.
    ldr r0, =__data_start
    ldr r1, =__data_end
    ldr r2, =__data_load
1:  cmp r0, r1
    bhs 2f
    ldrb r3, [r2], #1
    strb r3, [r0], #1
    b 1b
2:
    // Clear .bss.
    ldr r0, =__bss_start
    ldr r1, =__bss_end
    movs r3, #0
3:  cmp r0, r1
    bhs 4f
    strb r3, [r0], #1
    b 3b
4:
    bl hermes_boot
5:  wfi
    b 5b

    .thumb_func
__fault_entry:
    // Report the faulting PC, from whichever stack the hardware pushed its frame on.
    tst lr, #4
    ite eq
    mrseq r1, msp
    mrsne r1, psp
    ldr r1, [r1, #24]
    mrs r0, ipsr
    bl hermes_fatal

    // The hardware already saved r0-r3, r12, lr, pc and xPSR, and interrupts run on
    // MSP, so the handler needs only exc_return kept across its calls.
    .thumb_func
__irq_entry:
    push {{r4, lr}}
    mrs r0, ipsr
    bl hermes_irq
    bl hermes_irq_exit
    pop {{r4, pc}}

    .thumb_func
__pendsv_entry:
    cpsid i
    // Two words for hermes_pick_switch's out-parameter, plus lr and a word to keep the
    // stack aligned. r4-r11 pass through the call untouched, as callee-saved.
    push {{r0, lr}}
    sub sp, sp, #8
    mov r0, sp
    bl hermes_pick_switch
    cbz r0, 6f

    ldr r2, [sp, #0]
    ldr r3, [sp, #4]
    mrs r0, psp
    stmdb r0!, {{r4-r11}}
    str r0, [r2]
    ldr r0, [r3]
    ldmia r0!, {{r4-r11}}
    msr psp, r0
    // PendSV has the lowest priority, so nothing else is on MSP. Resetting it moves
    // handlers from the boot stack to the interrupt stack on the first switch.
    ldr r0, =__irq_stack_top
    msr msp, r0
    cpsie i
    // Return to thread mode on PSP, including on the first switch out of boot.
    ldr lr, =0xfffffffd
    bx lr
6:
    add sp, sp, #8
    pop {{r0, lr}}
    cpsie i
    bx lr

    .ltorg

    .section .bss.boot_psp, "aw", %nobits
    .balign 8
    .skip 64
__boot_psp_top:
    "#
);

unsafe extern "C" {
    static __vectors: u8;
}

const VTOR: *mut u32 = 0xe000_ed08 as *mut u32;
const ICSR: *mut u32 = 0xe000_ed04 as *mut u32;
const ICSR_PENDSVSET: u32 = 1 << 28;
const SHPR3: *mut u32 = 0xe000_ed20 as *mut u32;
const PENDSV_LOWEST_PRIORITY: u32 = 0xff << 16;

const SEMIHOSTING_SYS_EXIT: u32 = 0x18;
const ADP_STOPPED_APPLICATION_EXIT: u32 = 0x20026;
const ADP_STOPPED_RUN_TIME_ERROR: u32 = 0x20023;

const R4_TO_R11: usize = 8;
const R0: usize = 0;
const LR: usize = 5;
const PC: usize = 6;
const XPSR: usize = 7;
const HARDWARE_FRAME: usize = 8;
const XPSR_THUMB: usize = 1 << 24;

fn in_handler_mode() -> bool {
    let ipsr: u32;
    // SAFETY: reads a read-only special register.
    unsafe { asm!("mrs {}, ipsr", out(reg) ipsr, options(nomem, nostack)) };
    ipsr != 0
}

pub struct Cpu;

// SAFETY: the system registers are architectural, and the assembly above follows the
// contract described on each trait method.
unsafe impl Arch for Cpu {
    type IrqKey = u32;

    fn init() {
        // SAFETY: points at the aligned table above and gives PendSV the lowest
        // priority, which the design depends on.
        unsafe {
            VTOR.write_volatile(&raw const __vectors as u32);
            SHPR3.write_volatile(SHPR3.read_volatile() | PENDSV_LOWEST_PRIORITY);
        }
    }

    fn irq_lock() -> u32 {
        let primask: u32;
        // SAFETY: reads PRIMASK and masks interrupts.
        unsafe { asm!("mrs {}, primask", "cpsid i", out(reg) primask, options(nomem, nostack)) };
        primask
    }

    fn irq_unlock(key: u32) {
        if key == 0 {
            Self::irq_enable();
        }
    }

    fn irq_enable() {
        // SAFETY: unmasks interrupts.
        unsafe { asm!("cpsie i", options(nomem, nostack)) };
    }

    fn init_context(stack_top: *mut u8, arg: usize) -> Context {
        let sp = (stack_top as usize & !7) - (R4_TO_R11 + HARDWARE_FRAME) * size_of::<usize>();
        let frame = sp as *mut usize;
        // SAFETY: the caller owns the stack, and the frame fits below its top.
        unsafe {
            frame.write_bytes(0, R4_TO_R11 + HARDWARE_FRAME);
            let hardware = frame.add(R4_TO_R11);
            hardware.add(R0).write(arg);
            hardware.add(LR).write(usize::MAX);
            // The saved PC is an address, without the Thumb bit a function pointer has.
            hardware.add(PC).write(hermes_thread_main as *const () as usize & !1);
            hardware.add(XPSR).write(XPSR_THUMB);
        }
        Context { sp }
    }

    fn reschedule() {
        // SAFETY: pending PendSV is always allowed; it decides what to do when it runs.
        unsafe { ICSR.write_volatile(ICSR_PENDSVSET) };
        if !in_handler_mode() {
            // Open the window for PendSV to run. It returns here when this thread is
            // next scheduled, and the caller expects interrupts masked again.
            // SAFETY: the barriers make sure the pended exception is taken at once.
            unsafe { asm!("dsb", "cpsie i", "isb", "cpsid i", options(nostack)) };
        }
    }

    fn idle_wait() {
        // SAFETY: wfi wakes on a pending interrupt even with PRIMASK set, so one that
        // arrived before this point isn't lost.
        unsafe { asm!("wfi", options(nomem, nostack)) };
    }

    fn cycle_count() -> u64 {
        0
    }

    fn exit(code: ExitCode) -> ! {
        // 32-bit semihosting takes only a reason, so failure maps to QEMU exit 1.
        let reason = match code {
            ExitCode::Success => ADP_STOPPED_APPLICATION_EXIT,
            ExitCode::Failure => ADP_STOPPED_RUN_TIME_ERROR,
        };
        // SAFETY: semihosting call; the host stops the machine.
        unsafe {
            asm!(
                "bkpt #0xab",
                in("r0") SEMIHOSTING_SYS_EXIT,
                in("r1") reason,
            );
        }
        loop {
            // SAFETY: wfi has no memory effects.
            unsafe { asm!("wfi") };
        }
    }

    fn probe_regs_survive_preemption(seed: usize, iterations: usize) -> bool {
        let ok: usize;
        // SAFETY: r6, r7 and r11 can't be asm operands here, so they're saved by hand.
        // Every register holds a pattern, so the loop counter lives on this thread's
        // stack. Everything else used is a declared clobber.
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
                "movs r0, #1",
                "b 4f",
                "3:",
                "movs r0, #0",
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
    }

    fn probe_regs_survive_switch(seed: usize, f: extern "C" fn()) -> bool {
        let ok: usize;
        // SAFETY: as in probe_regs_survive_preemption; `f` follows the C ABI, so it
        // must preserve exactly what this checks.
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
                "movs r0, #0",
                "sub r3, r5, #5", "cmp r3, r4", "bne 3f",
                "sub r3, r6, #6", "cmp r3, r4", "bne 3f",
                "sub r3, r7, #7", "cmp r3, r4", "bne 3f",
                "sub r3, r8, #8", "cmp r3, r4", "bne 3f",
                "sub r3, r9, #9", "cmp r3, r4", "bne 3f",
                "sub r3, r10, #10", "cmp r3, r4", "bne 3f",
                "sub r3, r11, #11", "cmp r3, r4", "bne 3f",
                "movs r0, #1",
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
