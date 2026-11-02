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
    .equ HERMES_SMP, {smp}

    .section .text.boot, "ax"
    .arm
    .if HERMES_SMP
    // Where PSCI starts each other CPU, with what `Cpu::start_cpu` gave it in r0, which is its stack.
    // It does as the first does for its own registers, and leaves memory alone, and any caches that
    // are shared with the first, which is using them. PSCI hands over a CPU whose own are clean.
    .global __secondary_start
__secondary_start:
    cpsid if, #0x13
    mov r8, r0
    mrc p15, 0, r0, c1, c0, 0
    ldr r1, =((1 << 0) | (1 << 2) | (1 << 12))
    bic r0, r0, r1
    mcr p15, 0, r0, c1, c0, 0
    isb
    mov r0, #0
    mcr p15, 0, r0, c7, c5, 0
    mcr p15, 0, r0, c7, c5, 6
    mcr p15, 0, r0, c8, c7, 0
    dsb
    isb
    ldr r0, =__boot_root
    mov r9, #1
    b __boot_mmu
    .endif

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
    dsb
    isb

    // And the data caches as far as memory, by set and way, as what's further out comes on with these.
    bl __dcache_by_set_way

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
    mov r9, #0

__boot_mmu:
    mcr p15, 0, r0, c2, c0, 0   // TTBR0: walks in memory that's not in a cache
    mov r1, #0
    mcr p15, 0, r1, c2, c0, 2   // TTBCR: short descriptors, all from TTBR0
    mov r1, #1
    mcr p15, 0, r1, c3, c0, 0   // DACR: domain 0 by the tables' permissions, and others not at all
    mrc p15, 0, r1, c1, c0, 1
    orr r1, r1, #(1 << 6)
    mcr p15, 0, r1, c1, c0, 1   // ACTLR.SMP
    isb

    // SCTLR: enable M, C, Z and I, as the first and last of those are configured; low vectors for now; no TEX remap, access flag or alignment checks.
    mrc p15, 0, r0, c1, c0, 0
    ldr r1, =((1 << 0) | ({dcache} << 2) | (1 << 11) | ({icache} << 12))
    orr r0, r0, r1
    ldr r1, =((1 << 1) | (1 << 13) | (1 << 28) | (1 << 29))
    bic r0, r0, r1
    mcr p15, 0, r0, c1, c0, 0
    isb

    .if HERMES_SMP
    cmp r9, #0
    movne sp, r8
    blne hermes_secondary_main
    .endif
    ldr sp, =__stack_top
    bl hermes_boot
8:  wfi
    b 8b

    .ltorg

    .section .bss.boot_root, "aw", %nobits
    .balign 16384
__boot_root:
    .skip 16384
    "#,
    dcache = const cfg!(CONFIG_DCACHE) as u32,
    icache = const cfg!(CONFIG_ICACHE) as u32,
    smp = const cfg!(CONFIG_SMP) as u32,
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

    /// Gets another CPU going at `entry`, with `context` as what it finds in r0.
    #[cfg(CONFIG_SMP)]
    pub fn psci_cpu_on(cpu: usize, entry: usize, context: usize) -> bool {
        const PSCI_CPU_ON: u32 = 0x8400_0003;
        let result: i32;
        // SAFETY: a firmware call, which has that CPU run only what it's been told to.
        unsafe {
            asm!(".inst 0xe1400070", inlateout("r0") PSCI_CPU_ON => result, inlateout("r1") cpu => _,
                 inlateout("r2") entry => _, inlateout("r3") context => _);
        }
        result == 0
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

/// A Zynq's system-level control registers, which reset the machine, and have nothing to turn it off.
#[cfg(CONFIG_ARM32_ZYNQ_SLCR)]
mod board {
    use super::super::cortex_ar::{ADP_STOPPED_APPLICATION_EXIT, SEMIHOSTING_SYS_EXIT};
    use core::arch::asm;
    use hermes_dt::labels::slcr;

    const SLCR_UNLOCK: usize = slcr::REG_ADDR + 0x008;
    const UNLOCK_KEY: u32 = 0xdf0d;
    const PSS_RST_CTRL: usize = slcr::REG_ADDR + 0x200;
    const SOFT_RST: u32 = 1;

    pub fn reset() {
        // SAFETY: registers of the devicetree's node for this one thing, which resets the machine.
        unsafe {
            (SLCR_UNLOCK as *mut u32).write_volatile(UNLOCK_KEY);
            (PSS_RST_CTRL as *mut u32).write_volatile(SOFT_RST);
        }
    }

    pub fn power_off() {
        // SAFETY: semihosting call, as in `exit`.
        unsafe {
            asm!("svc #0x123456", in("r0") SEMIHOSTING_SYS_EXIT, in("r1") ADP_STOPPED_APPLICATION_EXIT);
        }
    }

    pub(crate) use super::a9_cycle_count as cycle_count;
}

/// A Versatile Express motherboard has a system controller, which does these by request.
#[cfg(all(CONFIG_CPU_CORTEX_A9, not(CONFIG_ARM32_ZYNQ_SLCR)))]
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

    pub(crate) use super::a9_cycle_count as cycle_count;
}

/// An A9 has no generic timer. Its global timer counts, whether or not it's the system timer.
#[cfg(CONFIG_CPU_CORTEX_A9)]
pub(crate) fn a9_cycle_count() -> u64 {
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

pub(crate) use board::cycle_count;
#[cfg(CONFIG_SMP)]
pub(crate) use board::psci_cpu_on;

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
