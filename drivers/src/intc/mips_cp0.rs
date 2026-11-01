//! A MIPS CPU's own eight interrupt lines, numbered from 0 as in the status and cause registers. Lines 0
//! and 1 are software's, and line 7 the timer's. There are no priorities but the order of checking.

use super::Controller;

pub struct MipsCp0;

impl Controller for MipsCp0 {
    const SOFT_LINE: u32 = 0;

    fn init() {
        for line in 0..8 {
            hermes_arch::set_line_enabled(line, false);
        }
    }

    fn enable(line: u32, _priority: u8) {
        if line < 8 {
            hermes_arch::set_line_enabled(line, true);
        }
    }

    fn disable(line: u32) {
        if line < 8 {
            hermes_arch::set_line_enabled(line, false);
        }
    }

    /// `cause` is the mask of what's pending and enabled: the highest first, as on most MIPS systems.
    fn claim(cause: usize) -> Option<u32> {
        let line = (cause as u32 & 0xff).checked_ilog2()?;
        if line < 2 {
            hermes_arch::set_soft_line(line, false);
        }
        Some(line)
    }

    fn complete(_line: u32) {}

    fn raise_soft() {
        hermes_arch::set_soft_line(Self::SOFT_LINE, true);
    }
}
