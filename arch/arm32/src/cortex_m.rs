//! The M profile with the Main Extension: Armv7-M, Armv7E-M and Armv8-M Mainline.
//!
//! Threads run on PSP and interrupts on MSP, which the hardware switches between by
//! itself. A context switch always happens in PendSV, the lowest-priority exception,
//! so it can't run until every interrupt has unwound.
//!
//! Armv8-M here means Secure state and nothing else: it resets there, and with no Non-secure
//! world to talk to, it behaves as the older architectures do, but for the stack limit registers.
//! With `CONFIG_TRUSTED_EXECUTION_NONSECURE` it's the other way round: the kernel runs in
//! Non-secure state, started by a Secure image, and each thread keeps its own EXC_RETURN, as one
//! switched out during a call into that image has to go back to Secure state. See
//! `docs/DESIGN.md` §7.40.
//!
//! With the floating point ABI, each thread has its own FP context, for as long as it uses
//! floating point at all, which the hardware keeps track of as CONTROL.FPCA, and shows to handlers
//! as bit 4 of EXC_RETURN being clear. The caller-saved half, s0-s15 and FPSCR, is in the exception
//! frame, and the other half goes in the thread's switch frame. See `docs/DESIGN.md` §7.19.

use core::arch::{asm, global_asm};
use core::sync::atomic::{AtomicUsize, Ordering};
use hermes_arch_api::{Arch, Context, ExitCode, ResetKind, hermes_thread_main};

global_asm!(
    r#"
    .section .text.boot, "ax"
    .syntax unified
    .thumb
    .global __vectors
    .balign {vector_align}
__vectors:
    .word __stack_top
    .word _start
    .word __nmi_entry           // NMI
    .word __fault_entry         // HardFault
    .word __fault_entry         // MemManage
    .word __fault_entry         // BusFault
    .word __fault_entry         // UsageFault
    .word 0
    .word 0
    .word 0
    .word 0
    .word __svc_entry           // SVCall
    .word __fault_entry         // DebugMonitor
    .word 0
    .word __pendsv_entry        // PendSV
    .word __irq_entry           // SysTick
    .rept {vector_lines}
    .word __irq_entry
    .endr

    // An NMI with something to handle it comes back to whatever it interrupted. Any other is
    // treated as what it was before there was such a thing: a fatal fault.
    .thumb_func
__nmi_entry:
    push {{r4, lr}}
    bl hermes_nmi
    pop {{r4, lr}}
    cbz r0, 9f
    bx lr
9:  b __fault_entry

    .thumb_func
    .global _start
_start:
    cpsid i
    .if {splim}
    ldr r0, =__stack_top
    ldr r1, =__stack_size
    subs r0, r0, r1
    msr msplim, r0
    .endif
    .if {fpu}
    // All of it, from the very start, for user mode as well: floating point is in the ABI, so
    // the compiler is free to use it anywhere. CPACR's fields for CP10 and CP11.
    ldr r0, =0xe000ed88
    ldr r1, [r0]
    orr r1, r1, #(0xf << 20)
    str r1, [r0]
    dsb
    isb
    .endif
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
    // In user mode only if returning to thread mode, on PSP, unprivileged.
    and r0, lr, #0xc
    cmp r0, #0xc
    bne 7f
    mrs r0, control
    tst r0, #1
    beq 7f

    // The thread ends here. Its stack may be the very thing at fault, so stay off it, and
    // don't believe what the hardware stacked. Clear the sticky fault status for the next one.
    ldr r0, =0xe000ed28
    ldr r1, [r0]
    str r1, [r0]
    ldr r1, [r0, #12]           // MMFAR
    // A system call that couldn't stack its frame stays pending, and must not get to run.
    ldr r2, =0xe000ed24         // SHCSR
    ldr r3, [r2]
    bic r3, r3, #(1 << 15)
    str r3, [r2]
    mrs r0, ipsr
    push {{r4, lr}}
    bl hermes_user_fault
    // The switch is pended, and happens as this exception ends.
    pop {{r4, lr}}
    bx lr
7:
    .if {mpu_guard}
    // The frame may be in the stack guard, which the kernel can't read either: the MPU goes off,
    // which on the way to a fatal error costs nothing, rather than faulting again until lockup.
    ldr r0, =0xe000ed94
    movs r2, #0
    str r2, [r0]
    dsb
    isb
    .endif
    // Report the faulting PC, from whichever stack the hardware pushed its frame on.
    tst lr, #4
    ite eq
    mrseq r1, msp
    mrsne r1, psp
    .if {coredump}
    // Every register as it was, for a core dump, in Zephyr's layout: r0 to r3, r12, lr, pc and xPSR
    // from the frame, the stack pointer from before it, then r4 to r11, which are as they were, and
    // a word to say they're there.
    ldr r0, =hermes_fault_regs
    add r2, r0, #36
    stmia r2, {{r4-r11}}
    ldmia r1, {{r2-r9}}
    stmia r0, {{r2-r9}}
    // The frame is 8 words, 26 with the FPU's, and a word more if the hardware aligned the stack.
    add r2, r1, #32
    tst lr, #0x10
    it eq
    addeq r2, r2, #72
    tst r9, #0x200
    it ne
    addne r2, r2, #4
    str r2, [r0, #32]
    movs r2, #1
    str r2, [r0, #68]
    .endif
    ldr r1, [r1, #24]
    mrs r0, ipsr
    bl hermes_fatal

    // System calls. The handler itself does as little as it can: a call may block, so it
    // needs to run as a thread. `svc #0` from user mode makes up an exception frame on the
    // thread's kernel stack, and "returns" privileged to __svc_thread there, which ends with
    // `svc #1` to come back. User mode's own registers stay in the frame on its stack, or,
    // for those that are callee-saved, are kept by everything between here and there.
    .thumb_func
__svc_entry:
    mrs r0, psp
    ldr r1, [r0, #24]
    ldrb r1, [r1, #-2]
    mrs r2, control
    cbnz r1, 8f

    tst r2, #1
    beq __fault_entry
    ldr r1, =HERMES_KERNEL_SP
    ldr r1, [r1]
    .if {fpu}
    // A thread with an FP context stays one in the kernel, so that a switch while it's there
    // keeps s16-s31 for it, which it has no other way of doing. That needs a frame of the same
    // kind here, whose floating point part gets loaded, so has to hold nothing of anyone's.
    tst lr, #0x10
    bne 10f
    movs r3, #0
    mov r12, #18
11: str r3, [r1, #-4]!
    subs r12, r12, #1
    bne 11b
10:
    .endif
    sub r1, r1, #32
    str r0, [r1, #0]
    movs r3, #0
    str r3, [r1, #4]
    .if {fpu}
    // For __svc_thread to keep, and hand back to the way home.
    str lr, [r1, #4]
    .endif
    str r3, [r1, #8]
    str r3, [r1, #12]
    str r3, [r1, #16]
    mov r3, #-1
    str r3, [r1, #20]
    ldr r3, =__svc_thread
    bic r3, r3, #1
    str r3, [r1, #24]
    mov r3, #0x01000000
    str r3, [r1, #28]
    msr psp, r1
    bic r2, r2, #1
    msr control, r2
    isb
    bx lr
8:
    // Only the kernel may come back this way.
    tst r2, #1
    bne __fault_entry
    ldr r1, [r0, #4]
    ldr r3, [r0, #0]
    str r3, [r1, #0]
    .if {fpu}
    // Back to the frame user mode came with, of whichever kind. A floating point part of the one
    // that got here is thrown away, so mustn't count as still in the registers: that would stop
    // user mode's own being loaded. And see __pendsv_entry for why it's never lazy in user mode.
    ldr lr, [r0, #8]
    ldr r0, =0xe000ef34
    ldr r3, [r0]
    bic r3, r3, #(1 << 30)
    bic r3, r3, #1
    str r3, [r0]
    .endif
    msr psp, r1
    orr r2, r2, #1
    msr control, r2
    isb
    bx lr

    // Arrives in thread mode, privileged, with r0 pointing at user mode's exception frame.
    .thumb_func
__svc_thread:
    push {{r0, r1}}
    sub sp, sp, #8
    ldr r1, [r0, #12]
    str r1, [sp, #0]
    ldr r1, [r0, #0]
    ldr r2, [r0, #4]
    ldr r3, [r0, #8]
    ldr r0, [r0, #16]
    bl hermes_syscall
    add sp, sp, #8
    pop {{r1, r2}}
    svc #1

    // The hardware already saved r0-r3, r12, lr, pc and xPSR, and interrupts run on
    // MSP, so the handler needs only exc_return kept across its calls.
    .thumb_func
__irq_entry:
    push {{r4, lr}}
    mrs r0, ipsr
    bl hermes_irq
    bl hermes_irq_exit
    pop {{r4, pc}}

    // Saves PSP, CONTROL and r4-r11. A thread's own stack holds them if it's privileged, but
    // a user thread's is the last place to keep CONTROL: another thread of its domain could
    // turn it into privileged, so those go at the top of its kernel stack, which is otherwise
    // empty while it's in user mode. That also keeps this write off a user-chosen address.
    .thumb_func
__pendsv_entry:
    cpsid i
    // Taken now, as the thread picked next may have its own. Two words follow for
    // hermes_pick_switch's out-parameter, which with lr keep the stack aligned.
    ldr r0, =HERMES_KERNEL_SP
    ldr r0, [r0]
    push {{r0, lr}}
    sub sp, sp, #8
    mov r0, sp
    bl hermes_pick_switch
    // Not cbz, which reaches only 126 bytes: with an FPU and stack limits, what's between is longer.
    cmp r0, #0
    beq 6f

    ldr r2, [sp, #0]
    ldr r3, [sp, #4]
    ldr r12, [sp, #8]
    mrs r0, psp
    mrs r1, control
    tst r1, #1
    it eq
    moveq r12, r0
    .if {exc_return_saved}
    // EXC_RETURN goes in the frame, as it's what says how to go back. With an FPU, it says whether
    // there's an FP context here; in Non-secure state, whether the thread was in the Secure image.
    ldr lr, [sp, #12]
    .endif
    .if {fpu}
    // Saving s16-s31 is an FP instruction, so it also has the hardware write out any of s0-s15
    // it has so far only made room for.
    tst lr, #0x10
    it eq
    vstmdbeq r12!, {{s16-s31}}
    .endif
    .if {exc_return_saved}
    stmdb r12!, {{r0, r1, r4-r11, lr}}
    .else
    stmdb r12!, {{r0, r1, r4-r11}}
    .endif
    str r12, [r2]
    ldr r0, [r3]
    .if {exc_return_saved}
    ldmia r0!, {{r1, r2, r4-r11, lr}}
    .else
    ldmia r0!, {{r1, r2, r4-r11}}
    .endif
    msr psp, r1
    msr control, r2
    .if {fpu}
    tst lr, #0x10
    bne 12f
    vldmia r0!, {{s16-s31}}
    b 13f
12:
    // The thread has no FP context, so when it starts one, it mustn't find another thread's
    // registers there. Without having just saved one, they're all clear already.
    ldr r1, [sp, #12]
    tst r1, #0x10
    bne 13f
    movs r1, #0
    vmsr fpscr, r1
    ldr r1, =__fp_zeroes
    vldmia r1, {{s0-s31}}
13:
    // Lazy stacking is for threads in the kernel. In user mode, the place it would write to later
    // is chosen by user mode, and could fault in whichever handler got there first, unable to
    // say whose fault it is. At the moment an exception is taken, it's a fault like any other.
    ldr r1, =0xe000ef34
    ldr r3, [r1]
    tst r2, #1
    ite ne
    bicne r3, r3, #(1 << 30)
    orreq r3, r3, #(1 << 30)
    str r3, [r1]
    .endif
    // PendSV has the lowest priority, so nothing else is on MSP. Resetting it moves
    // handlers from the boot stack to the interrupt stack on the first switch.
    ldr r0, =__irq_stack_top
    .if {splim}
    msr msp, r0
    ldr r1, =__irq_stack_size
    subs r0, r0, r1
    msr msplim, r0
    .else
    msr msp, r0
    .endif
    cpsie i
    .if {exc_return_saved}
    bx lr
    .else
    // Return to thread mode on PSP, including on the first switch out of boot.
    ldr lr, =0xfffffffd
    bx lr
    .endif
6:
    add sp, sp, #8
    pop {{r0, lr}}
    cpsie i
    bx lr

    .ltorg

    .if {fpu}
    .balign 4
__fp_zeroes:
    .rept 32
    .word 0
    .endr
    .endif

    .section .bss.boot_psp, "aw", %nobits
    .balign 8
    .skip {switch_frame_bytes}
__boot_psp_top:
    "#,
    vector_align = const VECTOR_ALIGN,
    vector_lines = const VECTOR_LINES,
    fpu = const FPU as u32,
    coredump = const cfg!(CONFIG_DEBUG_COREDUMP) as u32,
    splim = const SPLIM as u32,
    mpu_guard = const cfg!(CONFIG_MPU_STACK_GUARD) as u32,
    exc_return_saved = const EXC_RETURN_SAVED as u32,
    switch_frame_bytes = const (SWITCH_WORDS + FP_SAVED_WORDS) * size_of::<usize>(),
);

/// Whether this build's ABI uses the floating point registers.
const FPU: bool = cfg!(target_abi = "eabihf");
/// Whether this is Armv8-M, whose stacks have limit registers.
const V8M: bool = cfg!(arm32_v8m);
/// Whether the stack limit registers are set, as BUILTIN_STACK_GUARD asks: Armv8-M's
/// CPU_CORTEX_M_HAS_SPLIM is what lets it be asked for. Armv7-M's guard is the MPU's, in
/// `hermes_drivers::memprot::armv7m_mpu`, with MPU_STACK_GUARD.
const SPLIM: bool = cfg!(CONFIG_BUILTIN_STACK_GUARD);
/// Whether each thread keeps its own EXC_RETURN in its switch frame, rather than every thread
/// going back by the same one.
const EXC_RETURN_SAVED: bool = FPU || cfg!(CONFIG_TRUSTED_EXECUTION_NONSECURE);

/// Exception lines the vector table has room for, which is at least all that QEMU's machines have:
/// 124 on the AN505, and 128 on the AN547, and only 32 on the older images.
const VECTOR_LINES: usize = if V8M { 128 } else { 48 };
/// The size of the table's entries, rounded up to a power of two, as VTOR requires.
const VECTOR_ALIGN: usize = (16 + VECTOR_LINES).next_power_of_two() * size_of::<usize>();

unsafe extern "C" {
    static __vectors: u8;
}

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

const VTOR: *mut u32 = 0xe000_ed08 as *mut u32;
const ICSR: *mut u32 = 0xe000_ed04 as *mut u32;
const DEMCR: *mut u32 = 0xe000_edfc as *mut u32;
const DEMCR_TRCENA: u32 = 1 << 24;
const DWT_CTRL: *mut u32 = 0xe000_1000 as *mut u32;
const DWT_CTRL_CYCCNTENA: u32 = 1;
const DWT_CYCCNT: *mut u32 = 0xe000_1004 as *mut u32;
const ICSR_PENDSVSET: u32 = 1 << 28;
const SHPR3: *mut u32 = 0xe000_ed20 as *mut u32;
const PENDSV_LOWEST_PRIORITY: u32 = 0xff << 16;

const SEMIHOSTING_SYS_EXIT: u32 = 0x18;
const ADP_STOPPED_APPLICATION_EXIT: u32 = 0x20026;
const ADP_STOPPED_RUN_TIME_ERROR: u32 = 0x20023;

/// The stack the next system call or user mode trap runs on. Read by the assembly above.
#[unsafe(no_mangle)]
static mut HERMES_KERNEL_SP: usize = 0;

const SHCSR: *mut u32 = 0xe000_ed24 as *mut u32;
const SHCSR_ENABLE_FAULTS: u32 = (1 << 16) | (1 << 17) | (1 << 18);

/// Floating point context control, with whether exceptions leave stacking to be done lazily.
const FPCCR: *mut u32 = 0xe000_ef34 as *mut u32;
const FPCCR_LSPEN: u32 = 1 << 30;

/// PSP, CONTROL, r4-r11, and with floating point or in Non-secure state, EXC_RETURN.
const SWITCH_WORDS: usize = if EXC_RETURN_SAVED { 11 } else { 10 };
/// What's below the switch frame in a thread with an FP context: s16-s31.
const FP_SAVED_WORDS: usize = if FPU { 16 } else { 0 };
const SWITCH_PSP: usize = 0;
const SWITCH_EXC_RETURN: usize = 10;
/// To thread mode on PSP, as a thread with no FP context, with no regard to the security state:
/// a thread in Secure state has every bit set that this doesn't otherwise explain.
#[cfg(not(CONFIG_TRUSTED_EXECUTION_NONSECURE))]
const EXC_RETURN_THREAD_PSP: usize = 0xffff_fffd;
/// The same in Non-secure state, which a new thread starts in: S and ES clear.
#[cfg(CONFIG_TRUSTED_EXECUTION_NONSECURE)]
const EXC_RETURN_THREAD_PSP: usize = hermes_tz::nonsecure::EXC_RETURN_THREAD_PSP;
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

const AIRCR: *mut u32 = 0xe000_ed0c as *mut u32;
const AIRCR_VECTKEY: u32 = 0x05fa << 16;
const AIRCR_SYSRESETREQ: u32 = 1 << 2;

pub struct Cpu;

// SAFETY: a Cortex-M3, M4 or M33 has no caches, so doing nothing does it all.
#[cfg(not(CONFIG_CPU_HAS_DCACHE))]
unsafe impl hermes_arch_api::cache::Cache for Cpu {}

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
            // Faults from user mode are separate from HardFault, and so can be survived.
            SHCSR.write_volatile(SHCSR.read_volatile() | SHCSR_ENABLE_FAULTS);
            // The cycle counter, if the chip has one. It doesn't matter if not: writes are ignored.
            DEMCR.write_volatile(DEMCR.read_volatile() | DEMCR_TRCENA);
            DWT_CTRL.write_volatile(DWT_CTRL.read_volatile() | DWT_CTRL_CYCCNTENA);
        }
        // Not until now, as `.data` and `.bss` were set up with these off, and that's nothing to clean.
        #[cfg(CONFIG_ICACHE)]
        <Self as hermes_arch_api::cache::Cache>::instr_enable();
        #[cfg(CONFIG_DCACHE)]
        <Self as hermes_arch_api::cache::Cache>::data_enable();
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
        // Not `nomem`: this has to be a barrier to the compiler as well, or memory the lock protects
        // could be accessed outside it, and values cached across a wait for an interrupt to change them.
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
            frame.add(SWITCH_PSP).write(hardware as usize);
            if EXC_RETURN_SAVED {
                frame.add(SWITCH_EXC_RETURN).write(EXC_RETURN_THREAD_PSP);
            }
            hardware.add(R0).write(arg);
            hardware.add(LR).write(usize::MAX);
            // The saved PC is an address, without the Thumb bit a function pointer has.
            hardware.add(PC).write(hermes_thread_main as *const () as usize & !1);
            hardware.add(XPSR).write(XPSR_THUMB);
        }
        Context { sp }
    }

    unsafe fn enter_user(pc: usize, arg: usize, user_sp: usize, _kernel_sp: usize) -> ! {
        if FPU {
            // SAFETY: only says how exceptions are stacked from now on. See __pendsv_entry.
            unsafe { FPCCR.write_volatile(FPCCR.read_volatile() & !FPCCR_LSPEN) };
        }
        // SAFETY: this thread already runs on PSP, in thread mode. Changing the stack and then
        // dropping privilege leaves nothing for an interrupt in between to get wrong, and from
        // then on it can't come back except through an exception. Nothing of the kernel's stays
        // in a register. `pc` is a function pointer, so has the Thumb bit `bx` wants.
        unsafe {
            asm!(
                "mov sp, {user_sp}",
                "movs r3, #3",
                "msr control, r3",
                "isb",
                "movs r3, #0",
                "mov r2, r3",
                "mov r4, r3",
                "mov r5, r3",
                "mov r6, r3",
                "mov r7, r3",
                "mov r8, r3",
                "mov r9, r3",
                "mov r10, r3",
                "mov r11, r3",
                "mov r12, r3",
                "mov lr, r3",
                "bx r1",
                user_sp = in(reg) user_sp,
                in("r0") arg,
                in("r1") pc,
                options(noreturn),
            )
        }
    }

    fn set_kernel_stack(kernel_sp: usize) {
        // SAFETY: interrupts are masked, and handlers only read this.
        unsafe { HERMES_KERNEL_SP = kernel_sp };
    }

    #[cfg(CONFIG_BUILTIN_STACK_GUARD)]
    fn set_stack_limit(lowest: usize) {
        // The hardware ignores the low 3 bits, so this must not go down to meet them.
        let limit = lowest.next_multiple_of(8);
        // SAFETY: PSP isn't in use here: this is called from PendSV, on MSP. It's only used for
        // checking what's pushed onto PSP, once this thread is running.
        unsafe { asm!("msr psplim, {}", in(reg) limit, options(nomem, nostack)) };
    }

    #[cfg(CONFIG_CPU_HAS_ICACHE)]
    fn sync_icache(start: usize, size: usize) {
        crate::cache_m::sync_icache(start, size);
    }

    #[cfg(not(CONFIG_CPU_HAS_ICACHE))]
    fn sync_icache(_start: usize, _size: usize) {
        // SAFETY: only makes later instructions see earlier writes. This CPU has no caches.
        unsafe { asm!("dsb", "isb", options(nostack)) };
    }

    fn probe_privileged_operation() {
        const SCB_CPUID: *const u32 = 0xe000_ed00 as *const u32;
        // SAFETY: only reads a register, or traps.
        let _ = unsafe { SCB_CPUID.read_volatile() };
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
        unsafe { asm!("wfi", options(nostack)) };
    }

    /// The DWT's cycle counter, 32 bits wide. It's zero where there's no DWT, as on QEMU's Cortex-M3,
    /// whose registers read as zero and ignore writes. `timing` knows about that, and uses SysTick.
    fn cycle_count() -> u64 {
        // SAFETY: a read of a register that does nothing else, in a range that doesn't fault.
        u64::from(unsafe { DWT_CYCCNT.read_volatile() })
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
        // Zephyr's COREDUMP_TGT_ARM_CORTEX_M.
        3
    }

    #[cfg(CONFIG_DEBUG_COREDUMP)]
    fn coredump_registers(out: &mut [u8]) -> Option<(u16, usize)> {
        coredump::registers(out)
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

/// Registers as a fatal exception found them, saved by `__fault_entry`: r0 to r3, r12, lr, pc, xPSR,
/// sp and r4 to r11, and a word that's non-zero once they're there.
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
