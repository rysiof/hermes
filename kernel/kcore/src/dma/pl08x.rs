//! ARM's PL080 and PL081: the words of a channel's registers, and of its linked list items.

use super::{Adjust, Block, Capabilities, Direction, Invalid, Setup};

/// Transfers, each of the source's data unit, in one control word.
pub const MAX_TRANSFERS: usize = 0xfff;

pub const CTRL_I: u32 = 1 << 31;
const CTRL_DI: u32 = 1 << 27;
const CTRL_SI: u32 = 1 << 26;
const CTRL_DWIDTH_SHIFT: u32 = 21;
const CTRL_SWIDTH_SHIFT: u32 = 18;
const CTRL_DBSIZE_SHIFT: u32 = 15;
const CTRL_SBSIZE_SHIFT: u32 = 12;

pub const CONF_E: u32 = 1 << 0;
const CONF_SRC_PERIPHERAL_SHIFT: u32 = 1;
const CONF_DEST_PERIPHERAL_SHIFT: u32 = 6;
const CONF_FLOW_SHIFT: u32 = 11;
pub const CONF_IE: u32 = 1 << 14;
pub const CONF_ITC: u32 = 1 << 15;
pub const CONF_A: u32 = 1 << 17;
pub const CONF_H: u32 = 1 << 18;

/// One item of a chain, in memory for the controller to read: its registers' order, with the
/// control word last. Must be aligned to a word, and is only ever read by it.
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Lli {
    pub source: u32,
    pub dest: u32,
    pub next: u32,
    pub control: u32,
}

/// What a burst is called: 1, 4, 8, then powers of two up to 256.
fn burst_code(beats: u16) -> Result<u32, Invalid> {
    Ok(match beats {
        1 => 0,
        4 => 1,
        8 => 2,
        16 => 3,
        32 => 4,
        64 => 5,
        128 => 6,
        256 => 7,
        _ => return Err(Invalid::Burst),
    })
}

/// A control word, for `transfers` of data, all but the interrupt bit. Whether it interrupts is
/// for the chain, which knows which is the last.
pub fn control(setup: &Setup, block: &Block, transfers: usize) -> Result<u32, Invalid> {
    if transfers == 0 || transfers > MAX_TRANSFERS {
        return Err(Invalid::BlockTooLarge);
    }
    let width = |size: u8| u32::from(size).trailing_zeros();
    let increment = |adjust: Adjust, bit: u32| if adjust == Adjust::Increment { bit } else { 0 };
    Ok(transfers as u32
        | burst_code(setup.source_burst)? << CTRL_SBSIZE_SHIFT
        | burst_code(setup.dest_burst)? << CTRL_DBSIZE_SHIFT
        | width(setup.source_data_size) << CTRL_SWIDTH_SHIFT
        | width(setup.dest_data_size) << CTRL_DWIDTH_SHIFT
        | increment(block.source_adjust, CTRL_SI)
        | increment(block.dest_adjust, CTRL_DI))
}

/// A channel's configuration word, with both interrupts unmasked and the channel not yet enabled.
/// The flow is this controller's own: a peripheral as flow controller is left out.
pub fn configuration(setup: &Setup) -> u32 {
    let slot = u32::from(setup.slot);
    let (flow, peripherals) = match setup.direction {
        Direction::MemoryToMemory => (0, 0),
        Direction::MemoryToPeripheral => (1, slot << CONF_DEST_PERIPHERAL_SHIFT),
        Direction::PeripheralToMemory => (2, slot << CONF_SRC_PERIPHERAL_SHIFT),
    };
    flow << CONF_FLOW_SHIFT | peripherals | CONF_IE | CONF_ITC
}

/// One block as items, each as much as a control word can say, each followed by the next at
/// `next_address(index)`, and ending with `after` if there's more of the chain and an interrupt if there
/// isn't. Returns how many it took.
pub fn items_for_block(
    setup: &Setup,
    block: &Block,
    out: &mut [Lli],
    next_address: impl Fn(usize) -> u32,
    after: Option<u32>,
) -> Result<usize, Invalid> {
    let unit = usize::from(setup.source_data_size);
    let mut left = block.size / unit;
    let mut done = 0;
    let mut used = 0;
    let advance = |address: u64, adjust: Adjust, by: usize| match adjust {
        Adjust::Increment => address + by as u64,
        _ => address,
    };
    while left > 0 {
        let transfers = left.min(MAX_TRANSFERS);
        left -= transfers;
        let slot = out.get_mut(used).ok_or(Invalid::TooManyBlocks)?;
        let source = advance(block.source, block.source_adjust, done);
        let dest = advance(block.dest, block.dest_adjust, done);
        *slot = Lli {
            source: source as u32,
            dest: dest as u32,
            next: match (left > 0, after) {
                (true, _) => next_address(used + 1),
                (false, Some(after)) => after,
                (false, None) => 0,
            },
            control: control(setup, block, transfers)? | if left == 0 && after.is_none() { CTRL_I } else { 0 },
        };
        used += 1;
        done += transfers * unit;
    }
    Ok(used)
}

/// What's the same on each one but the number of channels and how many items there's room for.
pub const fn capabilities(channels: u32, max_blocks: usize, items: usize) -> Capabilities {
    Capabilities {
        channels,
        max_blocks,
        // Of the widest unit, so that's only what fits for that.
        max_block_size: (MAX_TRANSFERS * items) as u64,
        data_sizes: 0b111,
        max_burst: 256,
        burst_powers_of_two: true,
        directions: Capabilities::ALL_DIRECTIONS,
        fixed: true,
        decrement: false,
        equal_sizes: true,
        address_limit: 1 << 32,
        slots: 16,
        hardware_chain: true,
        suspends_chain: true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SETUP: Setup = Setup {
        direction: Direction::MemoryToMemory,
        source_data_size: 4,
        dest_data_size: 4,
        source_burst: 4,
        dest_burst: 8,
        slot: 0,
    };

    #[test]
    fn a_control_word_has_everything_in_its_place() {
        let word = control(&SETUP, &Block::new(0, 0, 400), 100).unwrap();
        assert_eq!(word & 0xfff, 100);
        assert_eq!(word >> 12 & 7, 1, "source burst of 4");
        assert_eq!(word >> 15 & 7, 2, "destination burst of 8");
        assert_eq!(word >> 18 & 7, 2, "source width of 4");
        assert_eq!(word >> 21 & 7, 2, "destination width of 4");
        assert_ne!(word & 1 << 26, 0, "source increments");
        assert_ne!(word & 1 << 27, 0, "destination increments");
        assert_eq!(word & CTRL_I, 0, "the chain's to say");
    }

    #[test]
    fn a_fixed_address_does_not_increment() {
        let block = Block::new(0, 0, 4).adjust(Adjust::Fixed, Adjust::Increment);
        assert_eq!(control(&SETUP, &block, 1).unwrap() & CTRL_SI, 0);
        let block = Block::new(0, 0, 4).adjust(Adjust::Increment, Adjust::Fixed);
        assert_eq!(control(&SETUP, &block, 1).unwrap() & CTRL_DI, 0);
    }

    #[test]
    fn bursts_are_only_of_what_it_has_a_name_for() {
        for (beats, code) in [(1, 0), (4, 1), (8, 2), (16, 3), (32, 4), (64, 5), (128, 6), (256, 7)] {
            assert_eq!(burst_code(beats), Ok(code));
        }
        for beats in [0, 2, 3, 5, 512] {
            assert_eq!(burst_code(beats), Err(Invalid::Burst));
        }
    }

    #[test]
    fn a_configuration_says_who_paces_it() {
        let conf = configuration(&SETUP);
        assert_eq!(conf >> 11 & 7, 0);
        assert_eq!(conf & CONF_E, 0);
        assert_ne!(conf & CONF_ITC, 0);
        assert_ne!(conf & CONF_IE, 0);
        let to = configuration(&Setup {
            direction: Direction::MemoryToPeripheral,
            slot: 5,
            ..SETUP
        });
        assert_eq!(to >> 11 & 7, 1);
        assert_eq!(to >> 6 & 0x1f, 5);
        let from = configuration(&Setup {
            direction: Direction::PeripheralToMemory,
            slot: 9,
            ..SETUP
        });
        assert_eq!(from >> 11 & 7, 2);
        assert_eq!(from >> 1 & 0x1f, 9);
    }

    fn at(index: usize) -> u32 {
        0x8000 + index as u32 * 16
    }

    #[test]
    fn a_block_that_fits_is_one_item_with_the_interrupt() {
        let mut out = [Lli::default(); 4];
        let block = Block::new(0x1000, 0x2000, 400);
        assert_eq!(items_for_block(&SETUP, &block, &mut out, at, None), Ok(1));
        assert_eq!(out[0].source, 0x1000);
        assert_eq!(out[0].dest, 0x2000);
        assert_eq!(out[0].next, 0);
        assert_eq!(out[0].control & 0xfff, 100);
        assert_ne!(out[0].control & CTRL_I, 0);
    }

    #[test]
    fn a_block_too_big_for_one_word_is_cut_and_adds_up() {
        let mut out = [Lli::default(); 4];
        let size = (MAX_TRANSFERS * 2 + 5) * 4;
        let block = Block::new(0x10000, 0x90000, size);
        assert_eq!(items_for_block(&SETUP, &block, &mut out, at, None), Ok(3));
        let mut expected = 0x10000;
        let mut total = 0;
        for (index, item) in out[..3].iter().enumerate() {
            assert_eq!(item.source, expected);
            assert_eq!(item.dest, expected + 0x80000);
            let transfers = (item.control & 0xfff) as usize;
            total += transfers * 4;
            expected += transfers as u32 * 4;
            assert_eq!(item.next, if index < 2 { at(index + 1) } else { 0 });
            assert_eq!(item.control & CTRL_I != 0, index == 2);
        }
        assert_eq!(total, size);
    }

    #[test]
    fn a_fixed_address_stays_the_same_across_items() {
        let mut out = [Lli::default(); 2];
        let block = Block::new(0x10000, 0x90000, (MAX_TRANSFERS + 1) * 4).adjust(Adjust::Increment, Adjust::Fixed);
        assert_eq!(items_for_block(&SETUP, &block, &mut out, at, None), Ok(2));
        assert_eq!(out[1].dest, 0x90000);
        assert_eq!(out[1].source, 0x10000 + MAX_TRANSFERS as u32 * 4);
    }

    #[test]
    fn more_of_a_chain_after_it_has_no_interrupt() {
        let mut out = [Lli::default(); 2];
        assert_eq!(
            items_for_block(&SETUP, &Block::new(0, 0, 4), &mut out, at, Some(0x9000)),
            Ok(1)
        );
        assert_eq!(out[0].next, 0x9000);
        assert_eq!(out[0].control & CTRL_I, 0);
    }

    #[test]
    fn running_out_of_room_is_an_error() {
        let mut out = [Lli::default(); 1];
        let block = Block::new(0, 0, (MAX_TRANSFERS + 1) * 4);
        assert_eq!(
            items_for_block(&SETUP, &block, &mut out, at, None),
            Err(Invalid::TooManyBlocks)
        );
    }
}
