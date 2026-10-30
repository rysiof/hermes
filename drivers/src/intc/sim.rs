//! The simulator's interrupt controller. `cause` is simply the line.

use super::Controller;

pub struct SimIntc;

impl Controller for SimIntc {
    const SOFT_LINE: u32 = hermes_arch::SOFT_LINE;

    fn init() {}

    fn enable(line: u32, _priority: u8) {
        hermes_arch::line_enable(line);
    }

    fn disable(line: u32) {
        hermes_arch::line_disable(line);
    }

    fn claim(cause: usize) -> Option<u32> {
        Some(cause as u32)
    }

    fn complete(_line: u32) {}

    fn raise_soft() {
        hermes_arch::line_raise(hermes_arch::SOFT_LINE);
    }
}
