//! Xilinx's ZDMA, on a ZynqMP: the words of its descriptors and registers. It has one register block per channel,
//! a simple mode with its descriptor in registers, and scatter gather with lists of them in memory,
//! one for each side, of which this uses linear ones, walked in order.

use super::{Block, Capabilities, Invalid, Setup};

/// A descriptor's size field.
pub const MAX_SIZE: u64 = (1 << 30) - 1;

pub const ISR_DONE: u32 = 1 << 10;
const ISR_AXI_WRITE: u32 = 1 << 9;
const ISR_AXI_READ: u32 = 1 << 8;
const ISR_AXI_DST_DESCRIPTOR: u32 = 1 << 7;
const ISR_AXI_SRC_DESCRIPTOR: u32 = 1 << 6;
const ISR_DST_ACCOUNT: u32 = 1 << 5;
const ISR_SRC_ACCOUNT: u32 = 1 << 4;
const ISR_BYTE_COUNT: u32 = 1 << 3;
const ISR_INVALID_APB: u32 = 1 << 0;
/// All that says it went wrong, as distinct from having happened.
pub const ISR_ERRORS: u32 = ISR_AXI_WRITE
    | ISR_AXI_READ
    | ISR_AXI_DST_DESCRIPTOR
    | ISR_AXI_SRC_DESCRIPTOR
    | ISR_DST_ACCOUNT
    | ISR_SRC_ACCOUNT
    | ISR_BYTE_COUNT
    | ISR_INVALID_APB;
/// All of the status register, which is written with ones to clear it.
pub const ISR_ALL: u32 = 0xfff;

pub const CTRL0_POINT_MEMORY: u32 = 1 << 6;
pub const CTRL2_ENABLE: u32 = 1;

const COMMAND_STOP: u32 = 2 << 3;
/// Reset's values, as QEMU and Xilinx's documentation have them, for what isn't set here.
const DATA_ATTR_DEFAULT: u32 = 0x483_d20f;
const DATA_ATTR_ARLEN_SHIFT: u32 = 14;
const DATA_ATTR_AWLEN_SHIFT: u32 = 0;
const DATA_ATTR_LEN_MASK: u32 = 0xf;

/// One side's description of one stretch of memory, as read from memory or from four registers.
/// It's aligned to its own size, as the hardware insists.
#[repr(C, align(16))]
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Descriptor {
    pub address: u64,
    pub size: u32,
    pub attributes: u32,
}

impl Descriptor {
    /// `last` is for the source's, which is the side that decides when to stop.
    pub fn new(address: u64, size: usize, last: bool) -> Self {
        Self {
            address,
            size: size as u32,
            attributes: if last { COMMAND_STOP } else { 0 },
        }
    }
}

/// Lists of source and destination descriptors for a chain. What's in these never needs to change.
pub fn descriptors(blocks: &[Block], source: &mut [Descriptor], dest: &mut [Descriptor]) -> Result<(), Invalid> {
    if blocks.len() > source.len() || blocks.len() > dest.len() {
        return Err(Invalid::TooManyBlocks);
    }
    for (index, block) in blocks.iter().enumerate() {
        let last = index + 1 == blocks.len();
        source[index] = Descriptor::new(block.source, block.size, last);
        dest[index] = Descriptor::new(block.dest, block.size, false);
    }
    Ok(())
}

/// `DATA_ATTR`: all but its burst lengths are as they come out of reset.
pub fn data_attributes(setup: &Setup) -> u32 {
    let len = |beats: u16| (u32::from(beats) - 1) & DATA_ATTR_LEN_MASK;
    DATA_ATTR_DEFAULT & !(DATA_ATTR_LEN_MASK << DATA_ATTR_ARLEN_SHIFT | DATA_ATTR_LEN_MASK << DATA_ATTR_AWLEN_SHIFT)
        | len(setup.source_burst) << DATA_ATTR_ARLEN_SHIFT
        | len(setup.dest_burst) << DATA_ATTR_AWLEN_SHIFT
}

pub const fn capabilities(channels: u32, max_blocks: usize, bus_bytes_log2: u32) -> Capabilities {
    Capabilities {
        channels,
        max_blocks,
        max_block_size: MAX_SIZE,
        data_sizes: (1 << (bus_bytes_log2 + 1)) - 1,
        max_burst: 16,
        burst_powers_of_two: false,
        directions: Capabilities::MEMORY_TO_MEMORY,
        // By `FIXED` bursts in simple mode, a bus width at a time rather than a data unit, so it's left out.
        fixed: false,
        decrement: false,
        equal_sizes: true,
        address_limit: 1 << 49,
        slots: 0,
        hardware_chain: true,
        suspends_chain: false,
    }
}

#[cfg(test)]
mod tests {
    use super::super::Direction;
    use super::*;

    #[test]
    fn a_descriptor_is_as_the_hardware_reads_it() {
        assert_eq!(size_of::<Descriptor>(), 16);
        assert_eq!(align_of::<Descriptor>(), 16);
        assert_eq!(core::mem::offset_of!(Descriptor, size), 8);
        assert_eq!(core::mem::offset_of!(Descriptor, attributes), 12);
    }

    #[test]
    fn only_the_last_source_descriptor_stops_it() {
        let blocks = [Block::new(0x1000, 0x2000, 8), Block::new(0x3000, 0x4000, 16)];
        let mut source = [Descriptor::default(); 2];
        let mut dest = [Descriptor::default(); 2];
        descriptors(&blocks, &mut source, &mut dest).unwrap();
        assert_eq!(
            source[0],
            Descriptor {
                address: 0x1000,
                size: 8,
                attributes: 0
            }
        );
        assert_eq!(
            source[1],
            Descriptor {
                address: 0x3000,
                size: 16,
                attributes: 2 << 3
            }
        );
        assert_eq!(
            dest[0],
            Descriptor {
                address: 0x2000,
                size: 8,
                attributes: 0
            }
        );
        assert_eq!(
            dest[1],
            Descriptor {
                address: 0x4000,
                size: 16,
                attributes: 0
            }
        );
    }

    #[test]
    fn a_chain_has_to_fit() {
        let blocks = [Block::new(0, 0, 8); 2];
        let mut source = [Descriptor::default(); 1];
        let mut dest = [Descriptor::default(); 2];
        assert_eq!(
            descriptors(&blocks, &mut source, &mut dest),
            Err(Invalid::TooManyBlocks)
        );
    }

    #[test]
    fn bursts_go_in_as_lengths_and_leave_the_rest() {
        let setup = Setup {
            direction: Direction::MemoryToMemory,
            source_data_size: 1,
            dest_data_size: 1,
            source_burst: 16,
            dest_burst: 1,
            slot: 0,
        };
        let word = data_attributes(&setup);
        assert_eq!(word >> 14 & 0xf, 15);
        assert_eq!(word & 0xf, 0);
        assert_eq!(word >> 26 & 3, 1, "incrementing reads, as out of reset");
        assert_eq!(word >> 12 & 3, 1, "incrementing writes, as out of reset");
    }

    #[test]
    fn a_data_unit_can_be_as_wide_as_its_bus() {
        assert_eq!(capabilities(8, 4, 4).data_sizes, 0b1_1111);
        assert_eq!(capabilities(8, 4, 3).data_sizes, 0b1111);
    }
}
