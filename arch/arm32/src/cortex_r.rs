//! The R profile: how a Cortex-R52 boots, and how the machine it's on is reset.
//!
//! It's Armv8-R, but this toolchain's nearest target is Armv7-R, so what that can't say goes through
//! assembler directives. The CPU starts at EL2, in Hyp mode, and the kernel runs at EL1: the rest is
//! as on the A profile, but for having an MPU, on which a background region gives the kernel its map.
//! So nothing has to be set up for Rust to run but the caches, and they're on for the same reason as
//! on the A profile: see there.

use super::cortex_ar::{ADP_STOPPED_APPLICATION_EXIT, ADP_STOPPED_RUN_TIME_ERROR, SEMIHOSTING_SYS_EXIT};
use core::arch::{asm, global_asm};
use hermes_arch_api::{ExitCode, ResetKind};

global_asm!(
    r#"
    .section .text.boot, "ax"
    .arm
    .arch armv8-r
    .global _start
_start:
    cpsid if
    mrs r0, cpsr
    and r0, r0, #0x1f
    cmp r0, #0x1a
    bne 1f

    // In Hyp mode. All that EL1 is to have comes from here: the implementation's own registers, by
    // HACTLR, and the counter and timer, by CNTHCTL. HCR stays as reset left it, so nothing traps.
    ldr r0, =0xffff
    mcr p15, 4, r0, c1, c0, 1
    mov r0, #3
    mcr p15, 4, r0, c14, c1, 0
    isb
    mov r0, #0x1d3              // SVC mode, with everything masked
    msr spsr_hyp, r0
    ldr r0, =1f
    msr elr_hyp, r0
    eret

1:  // At EL1, and to be sure of it, in SVC mode.
    cpsid if, #0x13

    // Copy .data from its load address, a no-op when ROM and RAM coincide.
    ldr r0, =__data_start
    ldr r1, =__data_end
    ldr r2, =__data_load
2:  cmp r0, r1
    bhs 3f
    ldrb r3, [r2], #1
    strb r3, [r0], #1
    b 2b
3:
    // Clear .bss.
    ldr r0, =__bss_start
    ldr r1, =__bss_end
    mov r3, #0
4:  cmp r0, r1
    bhs 5f
    str r3, [r0], #4
    b 4b
5:
    // A Cortex-R52 invalidates its caches itself at reset, unless a pin says not to, and this may not
    // have started from reset at all. So off, whatever got here, and invalidated, with nothing dirty in
    // them that anything here could depend on, as `.data` and `.bss` have already gone straight to memory.
    mrc p15, 0, r0, c1, c0, 0
    ldr r1, =((1 << 2) | (1 << 12))
    bic r0, r0, r1
    mcr p15, 0, r0, c1, c0, 0
    isb
    mov r0, #0
    mcr p15, 0, r0, c7, c5, 0   // ICIALLU
    mcr p15, 0, r0, c7, c5, 6   // BPIALL
    dsb
    isb
    bl __dcache_by_set_way

    // SCTLR: enable C and I, as they're configured. The MPU's for later.
    mrc p15, 0, r0, c1, c0, 0
    ldr r1, =(({dcache} << 2) | ({icache} << 12))
    orr r0, r0, r1
    mcr p15, 0, r0, c1, c0, 0
    isb

    ldr sp, =__stack_top
    bl hermes_boot
6:  wfi
    b 6b

    .ltorg
    .arch armv7-r
    "#,
    dcache = const cfg!(CONFIG_DCACHE) as u32,
    icache = const cfg!(CONFIG_ICACHE) as u32,
);

/// The generic timer's counter.
pub(crate) fn cycle_count() -> u64 {
    let (low, high): (u32, u32);
    // SAFETY: reads CNTPCT, a read-only counter.
    unsafe { asm!("mrrc p15, 0, {}, {}, c14", out(reg) low, out(reg) high, options(nomem, nostack)) };
    u64::from(high) << 32 | u64::from(low)
}

fn exit(code: ExitCode) -> ! {
    let reason = match code {
        ExitCode::Success => ADP_STOPPED_APPLICATION_EXIT,
        ExitCode::Failure => ADP_STOPPED_RUN_TIME_ERROR,
    };
    // SAFETY: semihosting call, as in `Cpu::exit`.
    unsafe {
        asm!("svc #0x123456", in("r0") SEMIHOSTING_SYS_EXIT, in("r1") reason);
    }
    loop {
        // SAFETY: wfi has no memory effects.
        unsafe { asm!("wfi") };
    }
}

/// QEMU's `mps3-an536` has no way to reset itself that this can find: neither register that does it
/// on other machines of the family is there on this one, as its log says. So this ends the image with
/// a failure, rather than pretending, by jumping back to the start, that devices have been reset.
pub(crate) fn reset(_kind: ResetKind) -> ! {
    exit(ExitCode::Failure)
}

/// This machine has no power controller, so this asks the debugger: semihosting's exit stops QEMU.
/// On real hardware without one attached, it would stop in a fault instead.
pub(crate) fn power_off() -> ! {
    exit(ExitCode::Success)
}
