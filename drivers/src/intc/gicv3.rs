//! ARM GICv3, for one CPU. Line numbers are GIC INTIDs: 0-15 SGIs, 16-31 PPIs,
//! 32 and up SPIs. SGI 0 is the soft line.

use super::Controller;
use core::arch::asm;
use hermes_dt::labels::gic as node;

const GICD: usize = node::REG_ADDR;
const GICD_CTLR: usize = GICD;
const GICD_IGROUPR: usize = GICD + 0x80;
const GICD_ISENABLER: usize = GICD + 0x100;
const GICD_ICENABLER: usize = GICD + 0x180;
const GICD_IPRIORITYR: usize = GICD + 0x400;
const CTLR_ENABLE_GRP1NS: u32 = 1 << 1;
const CTLR_ARE_NS: u32 = 1 << 4;

const GICR: usize = node::REG_ADDR_1;
const GICR_WAKER: usize = GICR + 0x14;
const GICR_SGI: usize = GICR + 0x1_0000;
const GICR_IGROUPR0: usize = GICR_SGI + 0x80;
const GICR_ISENABLER0: usize = GICR_SGI + 0x100;
const GICR_ICENABLER0: usize = GICR_SGI + 0x180;
const GICR_IPRIORITYR: usize = GICR_SGI + 0x400;
const WAKER_PROCESSOR_SLEEP: u32 = 1 << 1;
const WAKER_CHILDREN_ASLEEP: u32 = 1 << 2;

const SPURIOUS_FIRST: u64 = 1020;
const FIRST_SPI: u32 = 32;

fn read(addr: usize) -> u32 {
    // SAFETY: only called with GIC register addresses from the devicetree.
    unsafe { (addr as *const u32).read_volatile() }
}

fn write(addr: usize, value: u32) {
    // SAFETY: only called with GIC register addresses from the devicetree.
    unsafe { (addr as *mut u32).write_volatile(value) }
}

/// GIC priorities run from 0 (most urgent); keep them all above the mask of 0xff.
fn gic_priority(priority: u8) -> u8 {
    priority.saturating_mul(16).min(0xf0)
}

pub struct GicV3;

impl Controller for GicV3 {
    const SOFT_LINE: u32 = 0;

    fn init() {
        write(GICD_CTLR, CTLR_ENABLE_GRP1NS | CTLR_ARE_NS);

        write(GICR_WAKER, read(GICR_WAKER) & !WAKER_PROCESSOR_SLEEP);
        while read(GICR_WAKER) & WAKER_CHILDREN_ASLEEP != 0 {}

        // All local lines in group 1, which is what this CPU interface handles.
        write(GICR_IGROUPR0, !0);

        // SAFETY: system registers of the GIC CPU interface: use them rather than
        // MMIO, admit all priorities, and enable group 1.
        unsafe {
            asm!("msr ICC_SRE_EL1, {}", "isb", in(reg) 1u64 | 0b110);
            asm!("msr ICC_PMR_EL1, {}", in(reg) 0xffu64);
            asm!("msr ICC_IGRPEN1_EL1, {}", "isb", in(reg) 1u64);
        }
    }

    fn enable(line: u32, priority: u8) {
        let bit = 1 << (line % 32);
        if line < FIRST_SPI {
            write_byte(GICR_IPRIORITYR + line as usize, gic_priority(priority));
            write(GICR_ISENABLER0, bit);
        } else {
            let word = (line / 32) as usize * 4;
            write(GICD_IGROUPR + word, read(GICD_IGROUPR + word) | bit);
            write_byte(GICD_IPRIORITYR + line as usize, gic_priority(priority));
            write(GICD_ISENABLER + word, bit);
        }
    }

    fn disable(line: u32) {
        let bit = 1 << (line % 32);
        if line < FIRST_SPI {
            write(GICR_ICENABLER0, bit);
        } else {
            write(GICD_ICENABLER + (line / 32) as usize * 4, bit);
        }
    }

    fn claim(_cause: usize) -> Option<u32> {
        let intid: u64;
        // SAFETY: reading the acknowledge register claims the highest pending line.
        unsafe { asm!("mrs {}, ICC_IAR1_EL1", out(reg) intid) };
        (intid < SPURIOUS_FIRST).then_some(intid as u32)
    }

    fn complete(line: u32) {
        // SAFETY: signals end of interrupt for the claimed line.
        unsafe { asm!("msr ICC_EOIR1_EL1, {}", "isb", in(reg) u64::from(line)) };
    }

    fn raise_soft() {
        // Target list 1 (this CPU), INTID 0 in bits 24-27 and affinity 0.
        // SAFETY: only generates an SGI to this CPU.
        unsafe { asm!("msr ICC_SGI1R_EL1, {}", "isb", in(reg) 1u64) };
    }
}

fn write_byte(addr: usize, value: u8) {
    // SAFETY: only called with GIC priority registers, which allow byte access.
    unsafe { (addr as *mut u8).write_volatile(value) }
}
