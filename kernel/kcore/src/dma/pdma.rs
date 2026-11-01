//! SiFive's PDMA, on an FU540: the one word of a channel's settings. It's two per channel of one
//! block, with no chains and no pacing by a peripheral: it just reads and writes what it's told.

use super::{Capabilities, Setup};

pub const CONTROL_CLAIM: u32 = 1 << 0;
pub const CONTROL_RUN: u32 = 1 << 1;
pub const CONTROL_DONE_IE: u32 = 1 << 14;
pub const CONTROL_ERROR_IE: u32 = 1 << 15;
pub const CONTROL_DONE: u32 = 1 << 30;
pub const CONTROL_ERROR: u32 = 1 << 31;

const CONFIG_WSIZE_SHIFT: u32 = 24;
const CONFIG_RSIZE_SHIFT: u32 = 28;

/// The most it moves in one transaction, as a power of two.
const MAX_SIZE_LOG2: u32 = 6;

/// `NextConfig`: the log of the bytes in a transaction each way, with the most it can do. Asking for
/// different ones each way, it's for the hardware to say what it makes of them.
pub fn next_config(setup: &Setup) -> u32 {
    let log2 = |size: u8, burst: u16| (31 - (u32::from(size) * u32::from(burst)).leading_zeros()).min(MAX_SIZE_LOG2);
    log2(setup.dest_data_size, setup.dest_burst) << CONFIG_WSIZE_SHIFT
        | log2(setup.source_data_size, setup.source_burst) << CONFIG_RSIZE_SHIFT
}

pub const fn capabilities(max_blocks: usize) -> Capabilities {
    Capabilities {
        channels: 4,
        max_blocks,
        max_block_size: 1 << 40,
        data_sizes: 0b111_1111,
        max_burst: 64,
        burst_powers_of_two: true,
        directions: Capabilities::MEMORY_TO_MEMORY,
        fixed: false,
        decrement: false,
        equal_sizes: false,
        address_limit: 0,
        slots: 0,
        hardware_chain: false,
        suspends_chain: false,
    }
}

#[cfg(test)]
mod tests {
    use super::super::Direction;
    use super::*;

    fn setup(size: u8, burst: u16) -> Setup {
        Setup {
            direction: Direction::MemoryToMemory,
            source_data_size: size,
            dest_data_size: size,
            source_burst: burst,
            dest_burst: burst,
            slot: 0,
        }
    }

    #[test]
    fn both_sizes_are_the_log_of_a_transaction() {
        assert_eq!(next_config(&setup(1, 1)), 0);
        assert_eq!(next_config(&setup(8, 1)), 3 << 24 | 3 << 28);
        assert_eq!(next_config(&setup(4, 4)), 4 << 24 | 4 << 28);
    }

    #[test]
    fn each_way_has_its_own() {
        let mut different = setup(1, 1);
        different.dest_burst = 4;
        assert_eq!(next_config(&different), 2 << 24);
    }

    #[test]
    fn a_transaction_is_at_most_64_bytes() {
        assert_eq!(next_config(&setup(64, 4)), 6 << 24 | 6 << 28);
    }
}
