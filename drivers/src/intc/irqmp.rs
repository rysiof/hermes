//! Gaisler's IRQMP: lines 1 to 15, each a trap of the CPU's of that level, so there's only ever a
//! line to find, which the port hands over as it is. Taking the trap acknowledges the line.

use super::Controller;
use hermes_dt::chosen::intc as node;

const FORCE: usize = node::REG_ADDR + 0x08;
const CLEAR: usize = node::REG_ADDR + 0x0c;
const MASK: usize = node::REG_ADDR + 0x40;
const LINES: u32 = 16;

fn mask() -> *mut u32 {
    MASK as *mut u32
}

pub struct Irqmp;

impl Controller for Irqmp {
    /// Nothing on the machine has the lowest of them.
    const SOFT_LINE: u32 = 1;

    fn init() {
        // SAFETY: controller registers from the devicetree.
        unsafe {
            mask().write_volatile(0);
            (CLEAR as *mut u32).write_volatile(u32::MAX);
        }
    }

    fn enable(line: u32, _priority: u8) {
        if line < LINES {
            // SAFETY: as above, and only this CPU's mask of this line.
            unsafe { mask().write_volatile(mask().read_volatile() | 1 << line) };
        }
    }

    fn disable(line: u32) {
        if line < LINES {
            // SAFETY: as above.
            unsafe { mask().write_volatile(mask().read_volatile() & !(1 << line)) };
        }
    }

    fn claim(cause: usize) -> Option<u32> {
        Some(cause as u32)
    }

    fn complete(_line: u32) {}

    fn raise_soft() {
        // SAFETY: as above. The trap being taken clears it.
        unsafe { (FORCE as *mut u32).write_volatile(1 << Self::SOFT_LINE) };
    }
}
