use super::*;

const CAPS: Capabilities = Capabilities {
    channels: 4,
    max_blocks: 8,
    max_block_size: 4096,
    data_sizes: 0b111,
    max_burst: 16,
    burst_powers_of_two: true,
    directions: Capabilities::ALL_DIRECTIONS,
    fixed: true,
    decrement: false,
    equal_sizes: true,
    address_limit: 1 << 32,
    slots: 4,
    hardware_chain: true,
    suspends_chain: false,
};

const SOFTWARE: Capabilities = Capabilities {
    hardware_chain: false,
    ..CAPS
};

fn nothing(_: usize, _: u32, _: Event) {}

const A: Block = Block::new(0x1000, 0x2000, 64);
const B: Block = Block::new(0x3000, 0x4000, 128);
const C: Block = Block::new(0x5000, 0x6000, 256);

fn check(config: Config) -> Result<(), Invalid> {
    CAPS.check(&config)
}

#[test]
fn a_plain_config_is_valid() {
    assert_eq!(check(Config::memory_to_memory(&[A, B])), Ok(()));
}

#[test]
fn what_a_controller_cannot_do_is_refused() {
    let only_memory = Capabilities {
        directions: Capabilities::MEMORY_TO_MEMORY,
        ..CAPS
    };
    assert_eq!(
        only_memory.check(&Config::new(Direction::MemoryToPeripheral, &[A])),
        Err(Invalid::Direction)
    );
    assert_eq!(check(Config::memory_to_memory(&[])), Err(Invalid::NoBlocks));
    assert_eq!(check(Config::memory_to_memory(&[A; 9])), Err(Invalid::TooManyBlocks));
    assert_eq!(
        check(Config::memory_to_memory(&[Block::new(0x1000, 0x2000, 0)])),
        Err(Invalid::EmptyBlock)
    );
    assert_eq!(
        check(Config::memory_to_memory(&[Block::new(0x1000, 0x2000, 4097)])),
        Err(Invalid::BlockTooLarge)
    );
    assert_eq!(
        check(Config::memory_to_memory(&[A]).data_size(8)),
        Err(Invalid::DataSize)
    );
    assert_eq!(
        check(Config::memory_to_memory(&[A]).data_size(3)),
        Err(Invalid::DataSize)
    );
    assert_eq!(check(Config::memory_to_memory(&[A]).burst(32)), Err(Invalid::Burst));
    assert_eq!(check(Config::memory_to_memory(&[A]).burst(3)), Err(Invalid::Burst));
    assert_eq!(check(Config::memory_to_memory(&[A]).burst(0)), Err(Invalid::Burst));
    assert_eq!(
        check(Config::new(Direction::MemoryToPeripheral, &[A]).slot(4)),
        Err(Invalid::Slot)
    );
    assert_eq!(check(Config::memory_to_memory(&[A]).slot(4)), Ok(()));
}

#[test]
fn unequal_units_are_only_for_controllers_that_can() {
    let mut config = Config::memory_to_memory(&[A]);
    config.dest_data_size = 2;
    assert_eq!(check(config), Err(Invalid::UnequalDataSizes));
    let any = Capabilities {
        equal_sizes: false,
        ..CAPS
    };
    assert_eq!(any.check(&config), Ok(()));
    let mut config = Config::memory_to_memory(&[A]);
    config.dest_burst = 4;
    assert_eq!(check(config), Err(Invalid::UnequalBursts));
    assert_eq!(any.check(&config), Ok(()));
}

#[test]
fn addresses_and_sizes_go_by_the_data_unit() {
    let word = |source, dest, size| check(Config::memory_to_memory(&[Block::new(source, dest, size)]).data_size(4));
    assert_eq!(word(0x1000, 0x2000, 8), Ok(()));
    assert_eq!(word(0x1002, 0x2000, 8), Err(Invalid::Misaligned));
    assert_eq!(word(0x1000, 0x2001, 8), Err(Invalid::Misaligned));
    assert_eq!(word(0x1000, 0x2000, 6), Err(Invalid::Misaligned));
}

#[test]
fn addresses_have_to_be_within_reach_and_not_wrap() {
    let block = |source: u64, dest: u64| [Block::new(source, dest, 64)];
    assert_eq!(check(Config::memory_to_memory(&block((1 << 32) - 64, 0))), Ok(()));
    assert_eq!(
        check(Config::memory_to_memory(&block((1 << 32) - 63, 0))),
        Err(Invalid::AddressRange)
    );
    assert_eq!(
        check(Config::memory_to_memory(&block(0, 1 << 32))),
        Err(Invalid::AddressRange)
    );
    let everywhere = Capabilities {
        address_limit: 0,
        ..CAPS
    };
    assert_eq!(
        everywhere.check(&Config::memory_to_memory(&block(0xffff_ffff_0000_0000, 0))),
        Ok(())
    );
    assert_eq!(
        everywhere.check(&Config::memory_to_memory(&block(u64::MAX - 8, 0))),
        Err(Invalid::AddressRange)
    );
}

#[test]
fn a_fixed_address_only_needs_its_one_unit() {
    let block = [A.adjust(Adjust::Increment, Adjust::Fixed)];
    assert_eq!(check(Config::memory_to_memory(&block)), Ok(()));
    let high = [Block::new(0x1000, (1 << 32) - 1, 64).adjust(Adjust::Increment, Adjust::Fixed)];
    assert_eq!(check(Config::memory_to_memory(&high)), Ok(()));
    let no_fixed = Capabilities { fixed: false, ..CAPS };
    assert_eq!(no_fixed.check(&Config::memory_to_memory(&block)), Err(Invalid::Adjust));
}

#[test]
fn decrementing_covers_what_is_below_it() {
    let down = Capabilities {
        decrement: true,
        ..CAPS
    };
    let block = [Block::new(0x10ff, 0x2000, 256).adjust(Adjust::Decrement, Adjust::Increment)];
    assert_eq!(down.check(&Config::memory_to_memory(&block)), Ok(()));
    assert_eq!(check(Config::memory_to_memory(&block)), Err(Invalid::Adjust));
    let below_zero = [Block::new(0x10, 0x2000, 256).adjust(Adjust::Decrement, Adjust::Increment)];
    assert_eq!(
        down.check(&Config::memory_to_memory(&below_zero)),
        Err(Invalid::AddressRange)
    );
}

#[test]
fn channels_are_handed_out_lowest_first_and_only_once() {
    let mut set = ChannelSet::new(3);
    assert_eq!(set.request(None), Ok(0));
    assert_eq!(set.request(None), Ok(1));
    assert_eq!(set.request(None), Ok(2));
    assert_eq!(set.request(None), Err(DmaError::NoChannel));
    assert_eq!(set.in_use(), 3);
    assert_eq!(set.release(1), Ok(()));
    assert!(!set.is_taken(1));
    assert_eq!(set.request(None), Ok(1));
}

#[test]
fn releasing_what_is_not_taken_is_an_error() {
    let mut set = ChannelSet::new(2);
    assert_eq!(set.release(0), Err(DmaError::NotRequested));
    assert_eq!(set.release(2), Err(DmaError::BadChannel));
    assert_eq!(set.release(99), Err(DmaError::BadChannel));
    assert!(!set.is_taken(99));
}

#[test]
fn a_filter_chooses() {
    let mut set = ChannelSet::new(4);
    assert_eq!(set.request(Some(|channel| channel == 2)), Ok(2));
    assert_eq!(set.request(Some(|channel| channel == 2)), Err(DmaError::NoChannel));
    assert_eq!(set.request(Some(|channel| channel % 2 == 1)), Ok(1));
}

#[test]
fn the_most_channels_there_can_be_work() {
    let mut set = ChannelSet::new(32);
    for channel in 0..32 {
        assert_eq!(set.request(None), Ok(channel));
    }
    assert_eq!(set.request(None), Err(DmaError::NoChannel));
    assert_eq!(set.release(31), Ok(()));
    assert_eq!(set.request(None), Ok(31));
}

type Core = ChannelCore<4>;

fn running(config: Config, caps: &Capabilities) -> Core {
    let mut core = Core::new();
    core.configure(&config, caps).unwrap();
    core.start().unwrap();
    core
}

#[test]
fn nothing_starts_before_it_is_configured() {
    let mut core = Core::new();
    assert_eq!(core.start(), Err(DmaError::NotConfigured));
    assert_eq!(core.state(), State::Idle);
    assert_eq!(core.reload(0, 0, 4, &CAPS), Err(DmaError::NotConfigured));
}

#[test]
fn a_bad_config_changes_nothing() {
    let mut core = Core::new();
    core.configure(&Config::memory_to_memory(&[A]), &CAPS).unwrap();
    assert_eq!(
        core.configure(&Config::memory_to_memory(&[]), &CAPS),
        Err(Invalid::NoBlocks.into())
    );
    assert_eq!(core.blocks(), &[A]);
    assert_eq!(core.state(), State::Configured);
}

#[test]
fn more_blocks_than_it_keeps_are_refused_even_if_the_hardware_could() {
    let mut core = ChannelCore::<2>::new();
    assert_eq!(
        core.configure(&Config::memory_to_memory(&[A, B, C]), &CAPS),
        Err(Invalid::TooManyBlocks.into())
    );
}

#[test]
fn hardware_runs_a_chain_unless_told_each_block() {
    let core = running(Config::memory_to_memory(&[A, B]), &CAPS);
    assert!(core.is_chained());
    let mut core = Core::new();
    core.configure(&Config::memory_to_memory(&[A, B]), &CAPS).unwrap();
    assert_eq!(core.start(), Ok(Action::Chain));
    core.stop();
    core.configure(&Config::memory_to_memory(&[A, B]).notify(Notify::EachBlock), &CAPS)
        .unwrap();
    assert_eq!(core.start(), Ok(Action::Block(A)));
    core.stop();
    core.configure(&Config::memory_to_memory(&[A, B]), &SOFTWARE).unwrap();
    assert_eq!(core.start(), Ok(Action::Block(A)));
    core.stop();
    core.configure(&Config::memory_to_memory(&[A]), &CAPS).unwrap();
    assert_eq!(core.start(), Ok(Action::Block(A)));
    core.stop();
    core.configure(&Config::memory_to_memory(&[A, B]).cyclic(), &CAPS)
        .unwrap();
    assert_eq!(core.start(), Ok(Action::Block(A)));
}

#[test]
fn a_chain_the_hardware_runs_is_one_event() {
    let mut core = running(Config::memory_to_memory(&[A, B, C]), &CAPS);
    assert_eq!(core.on_done(), Some(Event::Complete));
    assert_eq!(core.take_next(), Action::None);
    assert_eq!(core.state(), State::Done);
    assert_eq!(core.copied(), 448);
    assert_eq!(core.pending(None), 0);
}

#[test]
fn blocks_run_in_order_when_stepping_and_quietly_unless_asked() {
    let mut core = running(Config::memory_to_memory(&[A, B, C]), &SOFTWARE);
    assert_eq!(core.on_done(), None);
    assert_eq!(core.take_next(), Action::Block(B));
    assert_eq!(core.on_done(), None);
    assert_eq!(core.take_next(), Action::Block(C));
    assert_eq!(core.on_done(), Some(Event::Complete));
    assert_eq!(core.take_next(), Action::None);
    assert_eq!(core.state(), State::Done);
}

#[test]
fn each_block_is_told_and_the_last_is_complete() {
    let mut core = running(Config::memory_to_memory(&[A, B, C]).notify(Notify::EachBlock), &CAPS);
    assert_eq!(core.on_done(), Some(Event::Block(0)));
    assert_eq!(core.take_next(), Action::Block(B));
    assert_eq!(core.on_done(), Some(Event::Block(1)));
    assert_eq!(core.take_next(), Action::Block(C));
    assert_eq!(core.on_done(), Some(Event::Complete));
}

#[test]
fn a_single_block_with_each_block_notification_is_one_event() {
    let mut core = running(Config::memory_to_memory(&[A]).notify(Notify::EachBlock), &CAPS);
    assert_eq!(core.on_done(), Some(Event::Complete));
}

#[test]
fn cyclic_goes_round_until_stopped() {
    let mut core = running(Config::memory_to_memory(&[A, B]).cyclic(), &CAPS);
    for round in 0..3 {
        assert_eq!(core.on_done(), Some(Event::Block(0)), "{round}");
        assert_eq!(core.take_next(), Action::Block(B));
        assert_eq!(core.on_done(), Some(Event::Block(1)), "{round}");
        assert_eq!(core.take_next(), Action::Block(A));
    }
    assert!(core.stop());
    assert_eq!(core.on_done(), None);
    assert_eq!(core.state(), State::Stopped);
}

#[test]
fn a_callback_stopping_it_keeps_the_next_from_starting() {
    let mut core = running(Config::memory_to_memory(&[A, B]).notify(Notify::EachBlock), &CAPS);
    assert_eq!(core.on_done(), Some(Event::Block(0)));
    assert!(core.stop());
    assert_eq!(core.take_next(), Action::None);
}

#[test]
fn a_stale_interrupt_after_stop_does_nothing() {
    let mut core = running(Config::memory_to_memory(&[A, B]).notify(Notify::EachBlock), &CAPS);
    assert!(core.stop());
    assert!(!core.stop());
    assert_eq!(core.on_done(), None);
    assert_eq!(core.on_error(DmaError::Bus), None);
    assert_eq!(core.state(), State::Stopped);
}

#[test]
fn it_can_be_started_again_after_anything() {
    let mut core = running(Config::memory_to_memory(&[A]), &CAPS);
    assert_eq!(core.start(), Err(DmaError::Busy));
    assert_eq!(core.on_done(), Some(Event::Complete));
    assert_eq!(core.start(), Ok(Action::Block(A)));
    core.stop();
    assert_eq!(core.start(), Ok(Action::Block(A)));
    assert_eq!(core.on_error(DmaError::Bus), Some(Event::Error(DmaError::Bus)));
    assert_eq!(core.state(), State::Failed(DmaError::Bus));
    assert_eq!(core.start(), Ok(Action::Block(A)));
}

#[test]
fn nothing_can_be_reconfigured_while_it_runs() {
    let mut core = running(Config::memory_to_memory(&[A]), &CAPS);
    assert_eq!(
        core.configure(&Config::memory_to_memory(&[B]), &CAPS),
        Err(DmaError::Busy)
    );
    assert_eq!(core.reload(0x1000, 0x2000, 4, &CAPS), Err(DmaError::Busy));
    assert_eq!(core.blocks(), &[A]);
}

#[test]
fn an_error_ends_the_chain() {
    let mut core = running(Config::memory_to_memory(&[A, B]).notify(Notify::EachBlock), &CAPS);
    assert_eq!(core.on_done(), Some(Event::Block(0)));
    assert_eq!(
        core.on_error(DmaError::Fault(3)),
        Some(Event::Error(DmaError::Fault(3)))
    );
    assert_eq!(core.take_next(), Action::None);
    assert_eq!(core.on_done(), None);
}

#[test]
fn reload_is_one_block_with_the_same_settings() {
    let mut core = Core::new();
    core.configure(
        &Config::memory_to_memory(&[A, B]).data_size(2).callback(nothing, 7),
        &CAPS,
    )
    .unwrap();
    assert_eq!(core.reload(0x7000, 0x8000, 32, &CAPS), Ok(()));
    assert_eq!(core.blocks(), &[Block::new(0x7000, 0x8000, 32)]);
    assert_eq!(core.setup().source_data_size, 2);
    assert_eq!(core.callback().unwrap().1, 7);
    assert_eq!(core.start(), Ok(Action::Block(Block::new(0x7000, 0x8000, 32))));
}

#[test]
fn reload_is_checked_like_a_config() {
    let mut core = Core::new();
    core.configure(&Config::memory_to_memory(&[A]).data_size(4), &CAPS)
        .unwrap();
    assert_eq!(core.reload(0x7001, 0x8000, 32, &CAPS), Err(Invalid::Misaligned.into()));
    assert_eq!(core.reload(0x7000, 0x8000, 0, &CAPS), Err(Invalid::EmptyBlock.into()));
    assert_eq!(core.blocks(), &[A]);
}

#[test]
fn reload_keeps_a_fixed_address_fixed() {
    let block = A.adjust(Adjust::Increment, Adjust::Fixed);
    let mut core = Core::new();
    core.configure(&Config::new(Direction::MemoryToPeripheral, &[block]), &CAPS)
        .unwrap();
    core.reload(0x9000, 0x4000, 8, &CAPS).unwrap();
    assert_eq!(core.blocks()[0].dest_adjust, Adjust::Fixed);
}

#[test]
fn suspending_holds_the_next_block_until_resumed() {
    let mut core = running(Config::memory_to_memory(&[A, B]), &SOFTWARE);
    assert_eq!(core.suspend(), Ok(false));
    assert_eq!(core.suspend(), Ok(false));
    assert_eq!(core.state(), State::Suspended);
    assert_eq!(core.on_done(), None);
    assert_eq!(core.take_next(), Action::None);
    assert_eq!(core.resume(), Ok(Action::Block(B)));
    assert_eq!(core.state(), State::Running);
    assert_eq!(core.resume(), Ok(Action::None));
}

#[test]
fn resuming_before_the_block_is_done_starts_nothing_more() {
    let mut core = running(Config::memory_to_memory(&[A, B]), &SOFTWARE);
    core.suspend().unwrap();
    assert_eq!(core.resume(), Ok(Action::None));
    assert_eq!(core.on_done(), None);
    assert_eq!(core.take_next(), Action::Block(B));
}

#[test]
fn a_callback_suspending_it_holds_the_next_block() {
    let mut core = running(Config::memory_to_memory(&[A, B]).notify(Notify::EachBlock), &SOFTWARE);
    assert_eq!(core.on_done(), Some(Event::Block(0)));
    core.suspend().unwrap();
    assert_eq!(core.take_next(), Action::None);
    assert_eq!(core.resume(), Ok(Action::Block(B)));
}

#[test]
fn a_chain_is_the_hardwares_to_pause() {
    let mut core = running(Config::memory_to_memory(&[A, B]), &CAPS);
    assert_eq!(core.suspend(), Ok(true));
    assert_eq!(core.resume(), Ok(Action::Chain));
}

#[test]
fn the_last_block_finishing_while_suspended_finishes_it() {
    let mut core = running(Config::memory_to_memory(&[A]), &SOFTWARE);
    core.suspend().unwrap();
    assert_eq!(core.on_done(), Some(Event::Complete));
    assert_eq!(core.state(), State::Done);
    assert_eq!(core.resume(), Err(DmaError::NotRunning));
}

#[test]
fn only_what_is_running_can_be_suspended() {
    let mut core = Core::new();
    assert_eq!(core.suspend(), Err(DmaError::NotRunning));
    assert_eq!(core.resume(), Err(DmaError::NotRunning));
    core.configure(&Config::memory_to_memory(&[A]), &CAPS).unwrap();
    assert_eq!(core.suspend(), Err(DmaError::NotRunning));
}

#[test]
fn stopping_while_suspended_with_a_block_parked_forgets_it() {
    let mut core = running(Config::memory_to_memory(&[A, B]), &SOFTWARE);
    core.suspend().unwrap();
    assert_eq!(core.on_done(), None);
    assert!(core.stop());
    assert_eq!(core.resume(), Err(DmaError::NotRunning));
    assert_eq!(core.start(), Ok(Action::Block(A)));
}

#[test]
fn pending_counts_what_is_left() {
    let mut core = Core::new();
    assert_eq!(core.pending(None), 0);
    core.configure(&Config::memory_to_memory(&[A, B, C]), &SOFTWARE)
        .unwrap();
    assert_eq!(core.pending(None), 448);
    core.start().unwrap();
    assert_eq!(core.pending(None), 448);
    assert_eq!(core.pending(Some(4)), 4 + 128 + 256);
    core.on_done();
    core.take_next();
    assert_eq!(core.pending(None), 384);
    assert_eq!(core.copied(), 64);
    core.on_done();
    core.take_next();
    core.on_done();
    assert_eq!(core.pending(None), 0);
    assert_eq!(core.copied(), 448);
}

#[test]
fn a_status_says_the_device_might_still_be_at_it_after_a_stop() {
    let mut core = running(Config::memory_to_memory(&[A]), &CAPS);
    core.stop();
    let status = core.status(true, None);
    assert!(status.busy);
    assert_eq!(status.state, State::Stopped);
    assert_eq!(status.direction, Some(Direction::MemoryToMemory));
    assert_eq!(Core::new().status(false, None).direction, None);
}

#[test]
fn segments_that_line_up_make_a_block_each() {
    let mut out = [EMPTY_BLOCK; 4];
    let count = blocks_from_segments(&[(0x100, 8), (0x200, 8)], &[(0x300, 8), (0x400, 8)], &mut out).unwrap();
    assert_eq!(
        &out[..count],
        &[Block::new(0x100, 0x300, 8), Block::new(0x200, 0x400, 8)]
    );
}

#[test]
fn segments_that_do_not_are_split_where_either_ends() {
    let mut out = [EMPTY_BLOCK; 4];
    let count = blocks_from_segments(&[(0x100, 12), (0x200, 4)], &[(0x300, 4), (0x400, 12)], &mut out).unwrap();
    assert_eq!(
        &out[..count],
        &[
            Block::new(0x100, 0x300, 4),
            Block::new(0x104, 0x400, 8),
            Block::new(0x200, 0x408, 4)
        ],
    );
}

#[test]
fn segments_have_to_add_up_and_fit() {
    let mut out = [EMPTY_BLOCK; 1];
    assert!(blocks_from_segments(&[(0x100, 8)], &[(0x300, 4)], &mut out).is_err());
    assert_eq!(
        blocks_from_segments(&[(0x100, 8), (0x200, 8)], &[(0x300, 16)], &mut out),
        Err(Invalid::TooManyBlocks)
    );
    assert_eq!(blocks_from_segments(&[], &[], &mut out), Err(Invalid::NoBlocks));
    assert_eq!(
        blocks_from_segments(&[(0x100, 0)], &[(0x300, 0)], &mut out),
        Err(Invalid::NoBlocks)
    );
}

#[test]
fn empty_segments_make_no_blocks() {
    let mut out = [EMPTY_BLOCK; 4];
    let count = blocks_from_segments(&[(0x100, 0), (0x200, 8)], &[(0x300, 8)], &mut out).unwrap();
    assert_eq!(&out[..count], &[Block::new(0x200, 0x300, 8)]);
}
