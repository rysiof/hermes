//! An Xtensa CPU's own interrupt lines, numbered as in its registers. Which is which is the CPU's
//! configuration, here QEMU's dc233c: line 6 is timer 0, and line 7 is software's, at level 1. So is every
//! line this uses, which is what comes through the kernel's exception vector.

use super::Controller;

pub struct XtensaCore;

const LINES: u32 = 32;

impl Controller for XtensaCore {
    const SOFT_LINE: u32 = 7;

    fn init() {}

    fn enable(line: u32, _priority: u8) {
        if line < LINES {
            hermes_arch::set_line_enabled(line, true);
        }
    }

    fn disable(line: u32) {
        if line < LINES {
            hermes_arch::set_line_enabled(line, false);
        }
    }

    /// `cause` is the mask of what's pending and enabled: the lowest first, as nothing here is
    /// more urgent than another. Software's line stays pending till cleared.
    fn claim(cause: usize) -> Option<u32> {
        let line = (cause != 0).then(|| cause.trailing_zeros())?;
        hermes_arch::clear_line(line);
        Some(line)
    }

    fn complete(_line: u32) {}

    fn raise_soft() {
        hermes_arch::raise_line(Self::SOFT_LINE);
    }
}
