//! The M profile's NVIC, of any version. A line is the exception number minus 16.

use super::Controller;
use hermes_dt::labels::nvic as node;

const ISER: usize = node::REG_ADDR;
const ICER: usize = node::REG_ADDR + 0x80;
const ISPR: usize = node::REG_ADDR + 0x100;
const IPR: usize = node::REG_ADDR + 0x300;

const EXC_SYSTICK: usize = 15;
const FIRST_IRQ_EXCEPTION: usize = 16;

/// SysTick isn't an NVIC line, so it gets the last number in the kernel's table,
/// which the SoC's own lines never reach.
pub const TIMER_LINE: u32 = hermes_config::NUM_IRQS - 1;

/// The last line on this SoC, unused by any device.
const SOFT_LINE: u32 = 31;

/// Only the top bits of each priority exist, and the lowest priority is PendSV's. There are 2 of
/// them in Armv6-M, and it's 3 on the Cortex-M3, so at least that on anything later.
///
/// Elsewhere than on Armv6-M the kernel's priority 0 is Zephyr's _IRQ_PRIO_OFFSET: below the faults' level,
/// which BASEPRI then never masks, and with `ZERO_LATENCY_IRQS` below the zero-latency ones and the SVC.
pub(crate) fn hw_priority(priority: u8) -> u8 {
    if hermes_config::ARMV6_M_ARMV8_M_BASELINE {
        priority.min(2) << 6
    } else {
        let priority = priority.saturating_add(hermes_arch::IRQ_PRIO_OFFSET);
        priority.min(6) << 5
    }
}

/// Programs and unmasks a line above irq_lock, at Zephyr's _EXC_ZERO_LATENCY_IRQS_PRIO, or with more
/// than one level kept for them, at `priority` among those.
#[cfg(CONFIG_ZERO_LATENCY_IRQS)]
pub fn enable_zero_latency(line: u32, priority: u8) {
    let level = zero_latency_level(priority, hermes_arch::ZERO_LATENCY_LEVELS);
    write_priority(line, hermes_arch::exc_prio(level));
    write_bit(ISER, line);
}

#[cfg(CONFIG_ZERO_LATENCY_IRQS)]
fn zero_latency_level(priority: u8, levels: u8) -> u8 {
    if levels == 1 {
        hermes_arch::EXC_ZERO_LATENCY_IRQS_PRIO
    } else {
        priority.min(levels - 1)
    }
}

/// Armv6-M can only reach these registers by the word, which works everywhere.
fn write_priority(line: u32, priority: u8) {
    let reg = (IPR + (line as usize & !3)) as *mut u32;
    let shift = (line % 4) * 8;
    // SAFETY: NVIC priority register, a byte per line.
    unsafe { reg.write_volatile(reg.read_volatile() & !(0xff << shift) | u32::from(priority) << shift) };
}

fn write_bit(base: usize, line: u32) {
    let reg = (base + (line as usize / 32) * 4) as *mut u32;
    // SAFETY: NVIC set/clear registers from the devicetree; writing 0 bits does nothing.
    unsafe { reg.write_volatile(1 << (line % 32)) };
}

pub struct Nvic;

impl Controller for Nvic {
    const SOFT_LINE: u32 = SOFT_LINE;

    fn init() {}

    fn enable(line: u32, priority: u8) {
        if line == TIMER_LINE {
            return;
        }
        write_priority(line, hw_priority(priority));
        write_bit(ISER, line);
    }

    fn disable(line: u32) {
        if line != TIMER_LINE {
            write_bit(ICER, line);
        }
    }

    fn claim(cause: usize) -> Option<u32> {
        match cause {
            EXC_SYSTICK => Some(TIMER_LINE),
            c if c >= FIRST_IRQ_EXCEPTION => Some((c - FIRST_IRQ_EXCEPTION) as u32),
            _ => None,
        }
    }

    fn complete(_line: u32) {}

    fn raise_soft() {
        write_bit(ISPR, SOFT_LINE);
    }
}
