//! Arithmetic for measuring with a cycle counter, however wide, at whatever frequency.

/// Cycles from `start` to `end` on a counter of this many bits, which has wrapped at most once.
pub const fn elapsed(start: u64, end: u64, bits: u32) -> u64 {
    let difference = end.wrapping_sub(start);
    if bits >= 64 {
        difference
    } else {
        difference & ((1 << bits) - 1)
    }
}

/// A counter's frequency in Hz, from how far it went while `ticks` of a clock of `tick_hz` went by.
pub const fn frequency(cycles: u64, ticks: u64, tick_hz: u64) -> u64 {
    if ticks == 0 {
        return 0;
    }
    (cycles as u128 * tick_hz as u128 / ticks as u128) as u64
}

/// How long that is, in nanoseconds, or zero if the frequency isn't known.
pub const fn to_nanoseconds(cycles: u64, hz: u64) -> u64 {
    if hz == 0 {
        return 0;
    }
    (cycles as u128 * 1_000_000_000 / hz as u128) as u64
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Rng;

    #[test]
    fn a_narrow_counter_can_wrap() {
        assert_eq!(elapsed(10, 25, 32), 15);
        assert_eq!(elapsed(0xffff_fff0, 0x10, 32), 0x20);
        assert_eq!(elapsed(u64::MAX - 1, 2, 64), 4);
        // A counter extended as if it were wider doesn't wrap in that way.
        assert_eq!(elapsed(0x1_0000_0000, 0x1_0000_0001, 64), 1);
        assert_eq!(elapsed(5, 5, 32), 0);
    }

    #[test]
    fn frequencies_and_times_of_a_known_clock() {
        assert_eq!(frequency(25_000_000, 1000, 1000), 25_000_000);
        assert_eq!(frequency(250_000, 10, 1000), 25_000_000);
        assert_eq!(frequency(1, 0, 1000), 0);
        assert_eq!(to_nanoseconds(25, 25_000_000), 1000);
        assert_eq!(to_nanoseconds(1, 1_000_000_000), 1);
        assert_eq!(to_nanoseconds(3, 2), 1_500_000_000);
        assert_eq!(to_nanoseconds(5, 0), 0);
    }

    #[test]
    fn nothing_overflows_where_it_might() {
        // A month at 5 GHz.
        let cycles = 5_000_000_000 * 86_400 * 30;
        assert_eq!(to_nanoseconds(cycles, 5_000_000_000), 86_400 * 30 * 1_000_000_000);
        assert_eq!(frequency(cycles, 86_400 * 30 * 1000, 1000), 5_000_000_000);
    }

    #[test]
    fn elapsed_undoes_adding_on_any_width() {
        let mut rng = Rng::new(1);
        for _ in 0..5000 {
            let bits = 1 + rng.below(64) as u32;
            let mask = if bits == 64 { u64::MAX } else { (1 << bits) - 1 };
            let start = rng.next() & mask;
            let step = rng.next() & mask;
            assert_eq!(elapsed(start, start.wrapping_add(step) & mask, bits), step);
        }
    }
}
