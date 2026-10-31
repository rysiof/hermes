//! ARM GICv3, for one CPU. Line numbers are GIC INTIDs: 0-15 SGIs, 16-31 PPIs,
//! 32 and up SPIs. SGI 0 is the soft line.

use super::{Controller, gic};
use gic::{FIRST_SPI, read, write};
use hermes_dt::labels::gic as node;

const GICD: usize = node::REG_ADDR;
const GICD_CTLR: usize = GICD + gic::GICD_CTLR;
const GICD_IGROUPR: usize = GICD + 0x80;
const CTLR_ENABLE_GRP1NS: u32 = 1 << 1;
const CTLR_ARE_NS: u32 = 1 << 4;

const GICR: usize = node::REG_ADDR_1;
const GICR_WAKER: usize = GICR + 0x14;
const GICR_SGI: usize = GICR + 0x1_0000;
const GICR_IGROUPR0: usize = GICR_SGI + 0x80;
const WAKER_PROCESSOR_SLEEP: u32 = 1 << 1;
const WAKER_CHILDREN_ASLEEP: u32 = 1 << 2;

/// This CPU's interface, in system registers, which have different names by architecture.
#[cfg(target_arch = "aarch64")]
mod icc {
    use core::arch::asm;

    pub fn enable_system_registers_and_group1() {
        // SAFETY: use the system registers rather than MMIO, admit all priorities, enable group 1.
        unsafe {
            asm!("msr ICC_SRE_EL1, {}", "isb", in(reg) 1u64 | 0b110);
            asm!("msr ICC_PMR_EL1, {}", in(reg) 0xffu64);
            asm!("msr ICC_IGRPEN1_EL1, {}", "isb", in(reg) 1u64);
        }
    }

    pub fn acknowledge() -> u32 {
        let intid: u64;
        // SAFETY: reading the acknowledge register claims the highest pending line.
        unsafe { asm!("mrs {}, ICC_IAR1_EL1", out(reg) intid) };
        intid as u32
    }

    pub fn end_of_interrupt(line: u32) {
        // SAFETY: signals end of interrupt for the claimed line.
        unsafe { asm!("msr ICC_EOIR1_EL1, {}", "isb", in(reg) u64::from(line)) };
    }

    pub fn soft_interrupt_to_self() {
        // Target list 1 (this CPU), INTID 0 in bits 24-27 and affinity 0.
        // SAFETY: only generates an SGI to this CPU.
        unsafe { asm!("msr ICC_SGI1R_EL1, {}", "isb", in(reg) 1u64) };
    }
}

#[cfg(target_arch = "arm")]
mod icc {
    use core::arch::asm;

    pub fn enable_system_registers_and_group1() {
        // SAFETY: as for AArch64, by the CP15 encodings of ICC_SRE, ICC_PMR and ICC_IGRPEN1.
        unsafe {
            asm!("mcr p15, 0, {}, c12, c12, 5", "isb", in(reg) 1u32 | 0b110);
            asm!("mcr p15, 0, {}, c4, c6, 0", in(reg) 0xffu32);
            asm!("mcr p15, 0, {}, c12, c12, 7", "isb", in(reg) 1u32);
        }
    }

    pub fn acknowledge() -> u32 {
        let intid: u32;
        // SAFETY: ICC_IAR1: reading it claims the highest pending line.
        unsafe { asm!("mrc p15, 0, {}, c12, c12, 0", out(reg) intid) };
        intid
    }

    pub fn end_of_interrupt(line: u32) {
        // SAFETY: ICC_EOIR1: signals end of interrupt for the claimed line.
        unsafe { asm!("mcr p15, 0, {}, c12, c12, 1", "isb", in(reg) line) };
    }

    pub fn soft_interrupt_to_self() {
        // SAFETY: ICC_SGI1R, 64 bits: target list 1 (this CPU), INTID 0 and affinity 0.
        unsafe { asm!("mcrr p15, 0, {}, {}, c12", "isb", in(reg) 1u32, in(reg) 0u32) };
    }
}

pub struct GicV3;

impl Controller for GicV3 {
    const SOFT_LINE: u32 = gic::SOFT_LINE;

    fn init() {
        write(GICD_CTLR, CTLR_ENABLE_GRP1NS | CTLR_ARE_NS);

        write(GICR_WAKER, read(GICR_WAKER) & !WAKER_PROCESSOR_SLEEP);
        while read(GICR_WAKER) & WAKER_CHILDREN_ASLEEP != 0 {}

        // All local lines in group 1, which is what this CPU interface handles.
        write(GICR_IGROUPR0, !0);

        icc::enable_system_registers_and_group1();
    }

    fn enable(line: u32, priority: u8) {
        if line < FIRST_SPI {
            gic::enable_in(GICR_SGI, line, priority);
        } else {
            let word = (line / 32) as usize * 4;
            write(GICD_IGROUPR + word, read(GICD_IGROUPR + word) | 1 << (line % 32));
            gic::enable_in(GICD, line, priority);
        }
    }

    fn disable(line: u32) {
        let block = if line < FIRST_SPI { GICR_SGI } else { GICD };
        gic::disable_in(block, line);
    }

    fn claim(_cause: usize) -> Option<u32> {
        let intid = icc::acknowledge();
        (intid < gic::SPURIOUS_FIRST).then_some(intid)
    }

    fn complete(line: u32) {
        icc::end_of_interrupt(line);
    }

    fn raise_soft() {
        icc::soft_interrupt_to_self();
    }
}
