//! ARM GICv2, for one CPU, with its CPU interface in memory. Line numbers are GIC INTIDs: 0-15
//! SGIs, 16-31 PPIs, 32 and up SPIs. SGI 0 is the soft line.
//!
//! A GICv1, as on a Cortex-A9, works the same as far as this goes. The differences it needs care
//! over are few levels of priority, which [`gic::gic_priority`] allows for; an SGI's ID coming with
//! the number of the CPU that sent it, which must go back on completing it; and SPIs that need a
//! target. All of those apply to a GICv2 too. Nothing here depends on the CPU's architecture.
//!
//! Interrupt groups aren't touched. Without security extensions there's only the one, signalled as
//! IRQ. With them, the same bit enables whichever group this security state can see, and in
//! non-secure state the firmware has already put everything meant for it in group 1.

use super::{Controller, gic};
use core::sync::atomic::{AtomicU32, Ordering};
use hermes_dt::labels::gic as node;

const GICD: usize = node::REG_ADDR;
const GICC: usize = node::REG_ADDR_1;

const GICD_ITARGETSR: usize = GICD + 0x800;
const GICD_SGIR: usize = GICD + 0xf00;
const SGIR_TARGET_SELF: u32 = 0b10 << 24;

const GICC_CTLR: usize = GICC;
const GICC_PMR: usize = GICC + 0x4;
const GICC_IAR: usize = GICC + 0xc;
const GICC_EOIR: usize = GICC + 0x10;
const CTLR_ENABLE: u32 = 1;
const PMR_ADMIT_ALL: u32 = 0xff;
const IAR_INTID: u32 = 0x3ff;

/// What the acknowledge register said of the source of the line being handled, which only an SGI
/// has, to give back on completing it. Interrupts don't nest, so there's one of these.
static CLAIMED_SOURCE: AtomicU32 = AtomicU32::new(0);

/// A mask of the one CPU reading it: the low byte of the first target register, which is banked,
/// says which CPU interface this CPU is on.
fn this_cpu() -> u8 {
    gic::read(GICD_ITARGETSR) as u8
}

pub struct GicV2;

impl Controller for GicV2 {
    const SOFT_LINE: u32 = gic::SOFT_LINE;

    fn init() {
        gic::write(GICD + gic::GICD_CTLR, CTLR_ENABLE);
        gic::write(GICC_PMR, PMR_ADMIT_ALL);
        gic::write(GICC_CTLR, CTLR_ENABLE);
    }

    fn enable(line: u32, priority: u8) {
        // With more than one CPU on the GIC, an SPI goes nowhere until it has a target. These are
        // read-only on an SGI or PPI, and with only the one CPU.
        if line >= gic::FIRST_SPI {
            gic::write_byte(GICD_ITARGETSR + line as usize, this_cpu());
        }
        gic::enable_in(GICD, line, priority);
    }

    fn disable(line: u32) {
        gic::disable_in(GICD, line);
    }

    fn claim(_cause: usize) -> Option<u32> {
        let acknowledged = gic::read(GICC_IAR);
        let line = acknowledged & IAR_INTID;
        if line >= gic::SPURIOUS_FIRST {
            return None;
        }
        CLAIMED_SOURCE.store(acknowledged & !IAR_INTID, Ordering::Relaxed);
        Some(line)
    }

    fn complete(line: u32) {
        gic::write(GICC_EOIR, line | CLAIMED_SOURCE.load(Ordering::Relaxed));
    }

    fn raise_soft() {
        gic::write(GICD_SGIR, SGIR_TARGET_SELF | gic::SOFT_LINE);
        // SAFETY: only orders the write above, so that the interrupt arrives no later than the next
        // instruction able to take it, on any Arm this is used with.
        unsafe { core::arch::asm!("dsb sy", "isb", options(nostack)) };
    }
}
