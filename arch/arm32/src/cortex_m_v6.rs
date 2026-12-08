//! The M profile without the Main Extension: Armv6-M, on QEMU's `microbit`, a Cortex-M0.
//!
//! As in `cortex_m`, threads run on PSP, interrupts on MSP, and a switch happens in PendSV, but with
//! much less to work with. It's Thumb-1, whose instructions mostly only reach r0-r7, and can push
//! and pop only those, so the higher registers go by way of the lower ones. There are no configurable
//! faults, just HardFault, and no MPU on this chip, so no user mode, and nothing to save but registers.

use core::arch::{asm, global_asm, naked_asm};
use core::sync::atomic::{AtomicUsize, Ordering};
use hermes_arch_api::cache::Cache;
use hermes_arch_api::{Arch, Context, ExitCode, ResetKind, hermes_thread_main};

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
    .word __nmi_entry           // NMI
    .word __fault_entry         // HardFault
    .word 0
    .word 0
    .word 0
    .word 0
    .word 0
    .word 0
    .word 0
    .word __fault_entry         // SVCall: there's no system call to make
    .word 0
    .word 0
    .word __pendsv_entry        // PendSV
    .word __irq_entry           // SysTick
    .rept 32
    .word __irq_entry
    .endr
    .global __vectors_end
__vectors_end:

    // An NMI with something to handle it comes back to whatever it interrupted. Any other is
    // treated as what it was before there was such a thing: a fatal fault.
    .thumb_func
__nmi_entry:
    push {{r4, lr}}
    bl hermes_nmi
    pop {{r4}}
    pop {{r1}}
    mov lr, r1
    cmp r0, #0
    beq 9f
    bx lr
9:  b __fault_entry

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
    ldrb r3, [r2]
    strb r3, [r0]
    adds r0, r0, #1
    adds r2, r2, #1
    b 1b
2:
    // Clear .bss.
    ldr r0, =__bss_start
    ldr r1, =__bss_end
    movs r3, #0
3:  cmp r0, r1
    bhs 4f
    strb r3, [r0]
    adds r0, r0, #1
    b 3b
4:
    bl hermes_boot
5:  wfi
    b 5b

    // Report the faulting PC, from whichever stack the hardware pushed its frame on.
    .thumb_func
__fault_entry:
    .if {coredump}
    // Every register as it was, for a core dump, in Zephyr's layout, as `cortex_m` has it. r4 to r11
    // first, while they still are: r0 to r3 are in the frame, so free to work with, but Thumb-1 stores
    // only low registers, so r8 to r11 go by way of r4 to r7 once those are saved.
    ldr r0, =hermes_fault_regs + 36
    stmia r0!, {{r4-r7}}
    mov r4, r8
    mov r5, r9
    mov r6, r10
    mov r7, r11
    stmia r0!, {{r4-r7}}
    .endif
    mov r0, lr
    movs r1, #4
    tst r0, r1
    bne 7f
    mrs r1, msp
    b 8f
7:  mrs r1, psp
8:
    .if {coredump}
    // Then r0 to r3, r12, lr, pc and xPSR from the frame, and the stack pointer from before it: 8 words
    // on, and a word more if the hardware aligned the stack, as xPSR's bit 9 says. There's no FPU.
    ldr r0, =hermes_fault_regs
    ldmia r1!, {{r4-r7}}
    stmia r0!, {{r4-r7}}
    ldmia r1!, {{r4-r7}}
    stmia r0!, {{r4-r7}}
    movs r2, #1
    lsls r3, r2, #9
    tst r7, r3
    beq 9f
    adds r1, r1, #4
9:  str r1, [r0, #0]
    str r2, [r0, #36]
    mov r1, r6
    .else
    ldr r1, [r1, #24]
    .endif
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

    // The switch frame goes below the hardware's, on the thread's stack: r4-r7, then r8-r11.
    .thumb_func
__pendsv_entry:
    cpsid i
    // Two words for hermes_pick_switch's out-parameter, and with lr, one more keeps it aligned.
    push {{r4, lr}}
    sub sp, sp, #8
    mov r0, sp
    bl hermes_pick_switch
    cmp r0, #0
    beq 6f

    ldr r2, [sp, #0]
    ldr r3, [sp, #4]
    mrs r0, psp
    subs r0, r0, #32
    str r0, [r2]
    stmia r0!, {{r4-r7}}
    mov r4, r8
    mov r5, r9
    mov r6, r10
    mov r7, r11
    stmia r0!, {{r4-r7}}
    ldr r0, [r3]
    adds r0, r0, #16
    ldmia r0!, {{r4-r7}}
    mov r8, r4
    mov r9, r5
    mov r10, r6
    mov r11, r7
    msr psp, r0
    subs r0, r0, #32
    ldmia r0!, {{r4-r7}}
    // PendSV has the lowest priority, so nothing else is on MSP. Resetting it moves
    // handlers from the boot stack to the interrupt stack on the first switch.
    ldr r0, =__irq_stack_top
    msr msp, r0
    cpsie i
    // Return to thread mode on PSP, including on the first switch out of boot.
    ldr r0, =0xfffffffd
    bx r0
6:
    add sp, sp, #8
    cpsie i
    pop {{r4, pc}}

    .ltorg

    .section .bss.boot_psp, "aw", %nobits
    .balign 8
    .skip 32
__boot_psp_top:
    "#,
    coredump = const cfg!(CONFIG_DEBUG_COREDUMP) as u32,
);

static NMI_HANDLER: AtomicUsize = AtomicUsize::new(0);

/// Says what to do about an NMI, which nothing can mask: `handler` returns whether that one was its
/// to deal with, and if not, it's a fatal fault. It must not touch anything that interrupts being
/// masked is supposed to protect, including all of the kernel.
pub fn set_nmi_handler(handler: fn() -> bool) {
    NMI_HANDLER.store(handler as usize, Ordering::SeqCst);
}

#[unsafe(no_mangle)]
extern "C" fn hermes_nmi() -> u32 {
    let handler = NMI_HANDLER.load(Ordering::SeqCst);
    if handler == 0 {
        return 0;
    }
    // SAFETY: only `set_nmi_handler` stores anything here, and it's a `fn() -> bool`.
    let handler: fn() -> bool = unsafe { core::mem::transmute(handler) };
    u32::from(handler())
}

const ICSR: *mut u32 = 0xe000_ed04 as *mut u32;
const ICSR_PENDSVSET: u32 = 1 << 28;
const SHPR3: *mut u32 = 0xe000_ed20 as *mut u32;
const PENDSV_LOWEST_PRIORITY: u32 = 0xff << 16;
/// Zephyr's _IRQ_PRIO_OFFSET. Armv6-M has no BASEPRI, so the lock is PRIMASK, which masks every priority
/// alike, and none is kept back from the kernel's interrupts.
pub const IRQ_PRIO_OFFSET: u8 = 0;
const AIRCR: *mut u32 = 0xe000_ed0c as *mut u32;
const AIRCR_VECTKEY: u32 = 0x05fa << 16;
const AIRCR_SYSRESETREQ: u32 = 1 << 2;

const SEMIHOSTING_SYS_EXIT: u32 = 0x18;
const ADP_STOPPED_APPLICATION_EXIT: u32 = 0x20026;
const ADP_STOPPED_RUN_TIME_ERROR: u32 = 0x20023;

/// r4-r11.
const SWITCH_WORDS: usize = 8;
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

/// Fills every register with a pattern from r0, and with r1 how many times, checks them.
#[unsafe(naked)]
unsafe extern "C" fn regs_survive_preemption(_seed: usize, _iterations: usize) -> usize {
    // Patterns in every register leave only memory for the count, and for r0 as the working
    // register, the seed: each has seed + its number in it. r0 is rebuilt from r1.
    naked_asm!(
        "push {{r4-r7, lr}}",
        "mov r2, r8",
        "mov r3, r9",
        "mov r4, r10",
        "mov r5, r11",
        "push {{r2-r5}}",
        "mov r2, r12",
        "push {{r1, r2}}",
        "mov r1, r0",
        "adds r2, r1, #1",
        "adds r3, r1, #2",
        "adds r4, r1, #3",
        "adds r5, r1, #4",
        "adds r6, r1, #5",
        "adds r7, r1, #6",
        "adds r0, r1, #7",
        "mov r8, r0",
        "mov r9, r2",
        "mov r10, r3",
        "mov r11, r4",
        "mov r12, r5",
        "mov lr, r6",
        "2:",
        "subs r0, r2, #1",
        "cmp r0, r1",
        "bne 3f",
        "subs r0, r3, #2",
        "cmp r0, r1",
        "bne 3f",
        "subs r0, r4, #3",
        "cmp r0, r1",
        "bne 3f",
        "subs r0, r5, #4",
        "cmp r0, r1",
        "bne 3f",
        "subs r0, r6, #5",
        "cmp r0, r1",
        "bne 3f",
        "subs r0, r7, #6",
        "cmp r0, r1",
        "bne 3f",
        "mov r0, r8",
        "subs r0, r0, #7",
        "cmp r0, r1",
        "bne 3f",
        "mov r0, r9",
        "cmp r0, r2",
        "bne 3f",
        "mov r0, r10",
        "cmp r0, r3",
        "bne 3f",
        "mov r0, r11",
        "cmp r0, r4",
        "bne 3f",
        "mov r0, r12",
        "cmp r0, r5",
        "bne 3f",
        "mov r0, lr",
        "cmp r0, r6",
        "bne 3f",
        "ldr r0, [sp]",
        "subs r0, r0, #1",
        "str r0, [sp]",
        "bne 2b",
        "movs r0, #1",
        "b 4f",
        "3:",
        "movs r0, #0",
        "4:",
        "pop {{r1, r2}}",
        "mov r12, r2",
        "pop {{r2-r5}}",
        "mov r8, r2",
        "mov r9, r3",
        "mov r10, r4",
        "mov r11, r5",
        "pop {{r4-r7, pc}}",
    )
}

/// Overwrites what a function may. It's all the caller of a function expects, in Thumb-1
/// as it would be anywhere, so this needs nothing but to be one.
#[unsafe(naked)]
unsafe extern "C" fn clobber_caller_saved() {
    naked_asm!(
        "mov r1, lr",
        "movs r0, #0",
        "subs r0, r0, #1",
        "movs r2, #0",
        "subs r2, r2, #1",
        "movs r3, #0",
        "subs r3, r3, #1",
        "mov r12, r0",
        "mov lr, r0",
        "bx r1",
    )
}

/// Fills every callee-saved register, from r0, calls r1, and checks them.
#[unsafe(naked)]
unsafe extern "C" fn regs_survive_call(_seed: usize, _f: extern "C" fn()) -> usize {
    naked_asm!(
        "push {{r4-r7, lr}}",
        "mov r2, r8",
        "mov r3, r9",
        "mov r4, r10",
        "mov r5, r11",
        "push {{r2-r5}}",
        "mov r4, r0",
        "adds r5, r4, #1",
        "adds r6, r4, #2",
        "adds r7, r4, #3",
        "adds r0, r4, #4",
        "mov r8, r0",
        "adds r0, r4, #5",
        "mov r9, r0",
        "adds r0, r4, #6",
        "mov r10, r0",
        "adds r0, r4, #7",
        "mov r11, r0",
        "sub sp, sp, #4",
        "blx r1",
        "add sp, sp, #4",
        "movs r2, #0",
        "subs r0, r5, #1",
        "cmp r0, r4",
        "bne 3f",
        "subs r0, r6, #2",
        "cmp r0, r4",
        "bne 3f",
        "subs r0, r7, #3",
        "cmp r0, r4",
        "bne 3f",
        "mov r0, r8",
        "subs r0, r0, #4",
        "cmp r0, r4",
        "bne 3f",
        "mov r0, r9",
        "subs r0, r0, #5",
        "cmp r0, r4",
        "bne 3f",
        "mov r0, r10",
        "subs r0, r0, #6",
        "cmp r0, r4",
        "bne 3f",
        "mov r0, r11",
        "subs r0, r0, #7",
        "cmp r0, r4",
        "bne 3f",
        "movs r2, #1",
        "3:",
        "mov r0, r2",
        "pop {{r2-r5}}",
        "mov r8, r2",
        "mov r9, r3",
        "mov r10, r4",
        "mov r11, r5",
        "pop {{r4-r7, pc}}",
    )
}

pub struct Cpu;

// SAFETY: a Cortex-M0 has no caches, so doing nothing does it all.
unsafe impl Cache for Cpu {}

// SAFETY: the system registers are architectural, and the assembly above follows the
// contract described on each trait method.
unsafe impl Arch for Cpu {
    type IrqKey = u32;

    fn init() {
        // SAFETY: gives PendSV the lowest priority, which the design depends on. Words are the only
        // access these registers have on this architecture, and there's no VTOR to set up: the
        // table has to be, and is, at address zero.
        unsafe { SHPR3.write_volatile(SHPR3.read_volatile() | PENDSV_LOWEST_PRIORITY) };
    }

    fn irq_lock() -> u32 {
        let primask: u32;
        // Not `nomem`: this has to be a barrier to the compiler as well, or memory the lock protects
        // could be accessed outside it, and values cached across a wait for an interrupt to change them.
        // SAFETY: reads PRIMASK and masks interrupts.
        unsafe { asm!("mrs {}, primask", "cpsid i", out(reg) primask, options(nostack)) };
        primask
    }

    fn irq_unlock(key: u32) {
        if key == 0 {
            Self::irq_enable();
        }
    }

    fn irq_enable() {
        // Not `nomem`, as above.
        // SAFETY: unmasks interrupts.
        unsafe { asm!("cpsie i", options(nostack)) };
    }

    fn init_context(stack_top: *mut u8, arg: usize) -> Context {
        let sp = (stack_top as usize & !7) - (SWITCH_WORDS + HARDWARE_FRAME) * size_of::<usize>();
        let frame = sp as *mut usize;
        // SAFETY: the caller owns the stack, and the frame fits below its top.
        unsafe {
            frame.write_bytes(0, SWITCH_WORDS + HARDWARE_FRAME);
            let hardware = frame.add(SWITCH_WORDS);
            hardware.add(R0).write(arg);
            hardware.add(LR).write(usize::MAX);
            // The saved PC is an address, without the Thumb bit a function pointer has.
            hardware.add(PC).write(hermes_thread_main as *const () as usize & !1);
            hardware.add(XPSR).write(XPSR_THUMB);
        }
        Context { sp }
    }

    unsafe fn enter_user(_pc: usize, _arg: usize, _user_sp: usize, _kernel_sp: usize) -> ! {
        unreachable!("this chip has no MPU, so no user mode: CONFIG_USERSPACE isn't set")
    }

    fn set_kernel_stack(_kernel_sp: usize) {}

    fn sync_icache(_start: usize, _size: usize) {
        // SAFETY: only makes later instructions see earlier writes. This CPU has no caches.
        unsafe { asm!("dsb", "isb", options(nostack)) };
    }

    fn probe_privileged_operation() {}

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
        unsafe { asm!("wfi", options(nostack)) };
    }

    /// Armv6-M has nothing that counts cycles.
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

    /// The architecture has one system reset request, so the two kinds are the same here.
    fn reset(_kind: ResetKind) -> ! {
        // SAFETY: writing the key with SYSRESETREQ asks for a reset. The barriers finish what's
        // outstanding first, as the architecture requires.
        unsafe {
            asm!("dsb", options(nomem, nostack));
            AIRCR.write_volatile(AIRCR_VECTKEY | AIRCR_SYSRESETREQ);
            asm!("dsb", options(nomem, nostack));
        }
        loop {
            // SAFETY: wfi has no memory effects.
            unsafe { asm!("wfi", options(nomem, nostack)) };
        }
    }

    /// This machine has no power controller, so this asks the debugger: semihosting's exit stops
    /// QEMU. On real hardware without one attached, it would stop in a fault instead.
    fn power_off() -> ! {
        Self::exit(ExitCode::Success)
    }

    fn coredump_target() -> u16 {
        // Zephyr's COREDUMP_TGT_ARM_CORTEX_M, whose block is the same on Armv6-M.
        3
    }

    #[cfg(CONFIG_DEBUG_COREDUMP)]
    fn coredump_registers(out: &mut [u8]) -> Option<(u16, usize)> {
        coredump::registers(out)
    }

    fn probe_regs_survive_preemption(seed: usize, iterations: usize) -> bool {
        // SAFETY: follows the C ABI, which is all the registers it changes are for.
        unsafe { regs_survive_preemption(seed, iterations) != 0 }
    }

    fn probe_clobber_caller_saved() {
        // SAFETY: as above.
        unsafe { clobber_caller_saved() };
    }

    fn probe_regs_survive_switch(seed: usize, f: extern "C" fn()) -> bool {
        // SAFETY: as above.
        unsafe { regs_survive_call(seed, f) != 0 }
    }
}

/// Registers as a fatal exception found them, saved by `__fault_entry`: r0 to r3, r12, lr, pc, xPSR,
/// sp and r4 to r11, and a word that's non-zero once they're there. As `cortex_m` has them.
#[cfg(CONFIG_DEBUG_COREDUMP)]
mod coredump {
    const WORDS: usize = 17;

    #[unsafe(no_mangle)]
    static mut hermes_fault_regs: [u32; WORDS + 1] = [0; WORDS + 1];

    /// Zephyr's architecture block, version 2, which has r4 to r11 as well as what the hardware stacks.
    pub fn registers(out: &mut [u8]) -> Option<(u16, usize)> {
        // SAFETY: written only on the way to a fatal error, which doesn't return, and read by that
        // error's handling. A plain copy of words.
        let saved = unsafe { core::ptr::read_volatile(&raw const hermes_fault_regs) };
        if saved[WORDS] == 0 {
            return None;
        }
        for (word, chunk) in saved[..WORDS].iter().zip(out.get_mut(..WORDS * 4)?.chunks_mut(4)) {
            chunk.copy_from_slice(&word.to_le_bytes());
        }
        Some((2, WORDS * 4))
    }
}
