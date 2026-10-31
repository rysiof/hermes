//! The A profile: how an Armv7-A CPU boots, and how the machine it's on is reset.
//!
//! The MMU goes on before any Rust runs, as with it off all memory is Strongly-ordered, where exclusive
//! accesses aren't dependable on real hardware. So do the caches, for the same reason. With the data
//! cache off Normal memory counts as Non-cacheable, which counts as Shareable whatever the tables say,
//! and an exclusive access there depends on a global monitor in the system, which many don't have. In
//! a cache, non-shareable, only the CPU's own monitor is involved. This code does not rely on that
//! being visible under QEMU, which doesn't model caches and whose exclusives always work.
//!
//! That needs a few things that nothing but real hardware can check: invalidating the data cache
//! first, which an A9 doesn't do by itself at reset, and `ACTLR.SMP`, which an A7 or A15 needs set
//! before its caches go on. Firmware may have locked that one in non-secure state, where the write is
//! ignored, and it then has already set it.

use super::cortex_ar::{ADP_STOPPED_RUN_TIME_ERROR, SEMIHOSTING_SYS_EXIT};
use core::arch::{asm, global_asm};
use hermes_arch_api::ResetKind;

global_asm!(
    r#"
    .section .text.boot, "ax"
    .arm
    .global _start
_start:
    cpsid if, #0x13

    // SCTLR as reset leaves it, whatever got here: everything off.
    mrc p15, 0, r0, c1, c0, 0
    ldr r1, =((1 << 0) | (1 << 2) | (1 << 12))
    bic r0, r0, r1
    mcr p15, 0, r0, c1, c0, 0
    isb

    // Throw away what the instruction cache, branch predictor and TLB say.
    mov r0, #0
    mcr p15, 0, r0, c7, c5, 0
    mcr p15, 0, r0, c7, c5, 6
    mcr p15, 0, r0, c8, c7, 0

    // And the first level of data cache, by set and way. What's further out isn't on yet.
    mcr p15, 2, r0, c0, c0, 0   // CSSELR: level 1 data
    isb
    mrc p15, 1, r1, c0, c0, 0   // CCSIDR
    ubfx r2, r1, #0, #3         // log2(words in a line) - 2
    add r2, r2, #4              // log2(bytes in a line)
    ubfx r3, r1, #3, #10        // ways - 1
    clz r4, r3                  // where the way goes in the operand
    ubfx r5, r1, #13, #15       // sets - 1
1:  mov r6, r3
2:  lsl r7, r6, r4
    lsl r8, r5, r2
    orr r7, r7, r8
    mcr p15, 0, r7, c7, c6, 2   // DCISW
    subs r6, r6, #1
    bge 2b
    subs r5, r5, #1
    bge 1b
    dsb

    // Copy .data from its load address, a no-op when ROM and RAM coincide.
    ldr r0, =__data_start
    ldr r1, =__data_end
    ldr r2, =__data_load
3:  cmp r0, r1
    bhs 4f
    ldrb r3, [r2], #1
    strb r3, [r0], #1
    b 3b
4:
    // Clear .bss, where the boot map is to go.
    ldr r0, =__bss_start
    ldr r1, =__bss_end
    mov r3, #0
5:  cmp r0, r1
    bhs 6f
    str r3, [r0], #4
    b 5b
6:
    // Identity map, 1 MiB at a time. Whatever holds RAM is Normal write-back, and everything else
    // Device, until the real map replaces this. Retained RAM is the last thing in RAM.
    ldr r0, =__boot_root
    ldr r1, =__text_start
    lsr r1, r1, #20
    ldr r2, =__retained_start
    lsr r2, r2, #20
    ldr r3, =0x140e             // write-back, kernel read-write, executable
    ldr r4, =0x416              // device, kernel read-write, never executable
    mov r5, #0
7:  cmp r5, r1
    movlo r6, r4
    movhs r6, r3
    cmp r5, r2
    movhi r6, r4
    orr r6, r6, r5, lsl #20
    str r6, [r0, r5, lsl #2]
    add r5, r5, #1
    cmp r5, #4096
    blo 7b
    dsb

    mcr p15, 0, r0, c2, c0, 0   // TTBR0: walks in memory that's not in a cache
    mov r1, #0
    mcr p15, 0, r1, c2, c0, 2   // TTBCR: short descriptors, all from TTBR0
    mov r1, #1
    mcr p15, 0, r1, c3, c0, 0   // DACR: domain 0 by the tables' permissions, and others not at all
    mrc p15, 0, r1, c1, c0, 1
    orr r1, r1, #(1 << 6)
    mcr p15, 0, r1, c1, c0, 1   // ACTLR.SMP
    isb

    // SCTLR: enable M, C, Z and I; low vectors for now; no TEX remap, access flag or alignment checks.
    mrc p15, 0, r0, c1, c0, 0
    ldr r1, =((1 << 0) | (1 << 2) | (1 << 11) | (1 << 12))
    orr r0, r0, r1
    ldr r1, =((1 << 1) | (1 << 13) | (1 << 28) | (1 << 29))
    bic r0, r0, r1
    mcr p15, 0, r0, c1, c0, 0
    isb

    ldr sp, =__stack_top
    bl hermes_boot
8:  wfi
    b 8b

    .ltorg

    .section .bss.boot_root, "aw", %nobits
    .balign 16384
__boot_root:
    .skip 16384
    "#
);

/// How reset and power off work on a machine with PSCI: QEMU's `virt` answers `hvc` itself, as it has
/// no firmware, and what it means to a CPU without EL2 is exactly this.
#[cfg(not(CONFIG_CPU_CORTEX_A9))]
mod board {
    use super::*;

    const PSCI_SYSTEM_OFF: u32 = 0x8400_0008;
    const PSCI_SYSTEM_RESET: u32 = 0x8400_0009;

    /// `hvc #0`, spelled out as the target's assembler doesn't take it. These functions take no
    /// arguments, and only return on failure.
    fn psci_call(function: u32) {
        // SAFETY: a firmware call, as above.
        unsafe {
            asm!(".inst 0xe1400070", inlateout("r0") function => _, lateout("r1") _, lateout("r2") _, lateout("r3") _);
        }
    }

    pub fn reset() {
        psci_call(PSCI_SYSTEM_RESET);
    }

    pub fn power_off() {
        psci_call(PSCI_SYSTEM_OFF);
    }

    /// The generic timer's counter.
    pub fn cycle_count() -> u64 {
        let (low, high): (u32, u32);
        // SAFETY: reads CNTPCT, a read-only counter.
        unsafe { asm!("mrrc p15, 0, {}, {}, c14", out(reg) low, out(reg) high, options(nomem, nostack)) };
        u64::from(high) << 32 | u64::from(low)
    }
}

/// A Versatile Express motherboard has a system controller, which does these by request.
#[cfg(CONFIG_CPU_CORTEX_A9)]
mod board {
    const SYS_CFGCTRL: *mut u32 = 0x1000_00a4 as *mut u32;
    const SYS_CFGSTAT: *const u32 = 0x1000_00a8 as *const u32;
    const STAT_COMPLETE: u32 = 1 << 0;
    const STAT_ERROR: u32 = 1 << 1;
    const CFG_START: u32 = 1 << 31;
    const CFG_WRITE: u32 = 1 << 30;
    const CFG_FUNCTION_SHIFT: u32 = 20;
    const FUNCTION_SHUTDOWN: u32 = 8;
    const FUNCTION_REBOOT: u32 = 9;

    /// Asks, and if the controller takes the request, waits for it to happen, however long that may
    /// take. It only returns if the controller refused.
    fn request(function: u32) {
        // SAFETY: registers of the system controller, for this one thing.
        unsafe {
            SYS_CFGCTRL.write_volatile(CFG_START | CFG_WRITE | function << CFG_FUNCTION_SHIFT);
            loop {
                let status = SYS_CFGSTAT.read_volatile();
                if status & STAT_ERROR != 0 {
                    return;
                }
                if status & STAT_COMPLETE != 0 {
                    core::arch::asm!("wfi");
                }
            }
        }
    }

    pub fn reset() {
        request(FUNCTION_REBOOT);
    }

    pub fn power_off() {
        request(FUNCTION_SHUTDOWN);
    }

    /// An A9 has no generic timer. Its global timer counts, whether or not it's the system timer.
    pub fn cycle_count() -> u64 {
        use hermes_dt::labels::gtimer;
        let low = gtimer::REG_ADDR as *const u32;
        let high = (gtimer::REG_ADDR + 4) as *const u32;
        // SAFETY: reads of a free-running counter, whose two halves can't be read in one go, so that
        // it's read until the high half stays the same.
        unsafe {
            loop {
                let before = high.read_volatile();
                let count = low.read_volatile();
                if high.read_volatile() == before {
                    return u64::from(before) << 32 | u64::from(count);
                }
            }
        }
    }
}

pub(crate) use board::cycle_count;

/// Ends the image with a failure, when asking for something else didn't.
fn request_failed() -> ! {
    // SAFETY: semihosting call, as in `exit`.
    unsafe {
        asm!("svc #0x123456", in("r0") SEMIHOSTING_SYS_EXIT, in("r1") ADP_STOPPED_RUN_TIME_ERROR);
    }
    loop {
        // SAFETY: wfi has no memory effects.
        unsafe { asm!("wfi") };
    }
}

/// Neither way of asking has a warm reset, so the two kinds are the same here.
pub(crate) fn reset(_kind: ResetKind) -> ! {
    board::reset();
    request_failed()
}

pub(crate) fn power_off() -> ! {
    board::power_off();
    request_failed()
}
