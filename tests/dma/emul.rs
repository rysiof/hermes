//! The API from one end to the other, with a controller in software on every board, including the
//! things no model can be got to do on demand: stopping half way, and failing.
#![no_std]
#![no_main]
#![allow(dead_code)]

include!("common.rs");

use hermes_drivers::dma::emul::emul0::CONTROLLER as ENGINE;
use hermes_kcore::dma::Adjust;

fn dma() -> &'static DmaRef {
    static API: DmaRef = &ENGINE;
    &API
}

static OWNED_SOURCE: Owned = Owned(core::cell::UnsafeCell::new(DmaAligned::new([0; 64])));
static OWNED_DEST: Owned = Owned(core::cell::UnsafeCell::new(DmaAligned::new([0; 64])));

hermes::ktest! {
    fn it_is_found_by_its_label() {
        assert!(hermes::dma::get("emul0").is_some());
        assert!(hermes::dma::get("emul1").is_some());
        assert!(hermes::dma::get("emul2").is_none());
        assert_eq!(channels_of(controller("emul0")), 4);
        assert_eq!(channels_of(controller("emul1")), 2);
    }

    fn bytes_of_every_size_and_alignment() {
        patterns_by_size_and_alignment(controller("emul0"), 1);
    }

    fn words_of_every_size_and_alignment() {
        patterns_by_size_and_alignment(controller("emul1"), 4);
    }

    fn sizes_and_bursts() {
        data_sizes_and_bursts(controller("emul0"), &[1, 2, 16]);
    }

    fn a_chain() {
        chain_at_end(controller("emul0"));
    }

    fn a_chain_told_of_each_block() {
        chain_each_block(controller("emul0"));
    }

    fn each_channel_works() {
        every_channel(controller("emul0"));
        every_channel(controller("emul1"));
    }

    fn reloading() {
        reload(controller("emul0"));
    }

    fn what_is_refused() {
        refusals(controller("emul0"));
    }

    fn stopping_from_a_callback() {
        stop_part_way(dma());
    }

    fn two_at_once() {
        two_channels(controller("emul0"));
    }

    fn going_round() {
        cyclic(dma());
    }

    fn going_round_until_told() {
        let dma = controller("emul0");
        let channel = dma.request_channel(None).unwrap();
        prepare(970);
        reset_heard();
        let block = [Block::new(source_address(0), dest_address(0), 32)];
        let config = Config::memory_to_memory(&block).cyclic().callback(listen, ARG);
        // SAFETY: this test's own memory, got ready by `prepare`.
        unsafe { dma.configure(channel, &config).unwrap() };
        dma.start(channel).unwrap();
        wait_until("three rounds", || HEARD.blocks.load(SeqCst) >= 3);
        assert_eq!(HEARD.completes.load(SeqCst), 0);
        dma.stop(channel).unwrap();
        wait_until("idle", || !dma.status(channel).unwrap().busy);
        let rounds = HEARD.blocks.load(SeqCst);
        assert_eq!(dma.status(channel).unwrap().state, State::Stopped);
        hermes::time::sleep(5);
        assert_eq!(HEARD.blocks.load(SeqCst), rounds, "nothing after stopping");
        dma.release_channel(channel).unwrap();
    }

    fn a_fixed_address_gets_each_in_turn_and_keeps_the_last() {
        let dma = controller("emul0");
        let channel = dma.request_channel(None).unwrap();
        prepare(1000);
        let block = [Block::new(source_address(0), dest_address(8), 16).adjust(Adjust::Increment, Adjust::Fixed)];
        raw_copy(dma, channel, Config::new(hermes::dma::Direction::MemoryToPeripheral, &block));
        assert_eq!(dest_byte(8), pattern(1000, 15));
        assert_eq!(dest_byte(9), UNTOUCHED);
        dma.release_channel(channel).unwrap();
    }

    fn a_decrementing_source_reverses_it() {
        let dma = controller("emul0");
        let channel = dma.request_channel(None).unwrap();
        prepare(1001);
        let block = [Block::new(source_address(15), dest_address(0), 16).adjust(Adjust::Decrement, Adjust::Increment)];
        raw_copy(dma, channel, Config::memory_to_memory(&block));
        for at in 0..16 {
            assert_eq!(dest_byte(at), pattern(1001, 15 - at));
        }
        dma.release_channel(channel).unwrap();
    }

    fn a_failure_reaches_the_callback_and_leaves_it_usable() {
        let dma = controller("emul0");
        let channel = dma.request_channel(None).unwrap();
        prepare(1002);
        reset_heard();
        ENGINE.hardware().fail_after(channel, 16, DmaError::Bus);
        let block = [Block::new(source_address(0), dest_address(0), 64)];
        // SAFETY: this test's own memory, got ready by `prepare`.
        unsafe { dma.configure(channel, &Config::memory_to_memory(&block).callback(listen, ARG)).unwrap() };
        dma.start(channel).unwrap();
        wait_until("the failure", || HEARD.errors.load(SeqCst) > 0);
        assert_eq!(HEARD.last_error_is_bus.load(SeqCst), 1);
        assert_eq!(HEARD.completes.load(SeqCst), 0);
        wait_until("idle", || !dma.status(channel).unwrap().busy);
        assert_eq!(dma.status(channel).unwrap().state, State::Failed(DmaError::Bus));
        dest_for_cpu();
        assert_copied(1002, 0, 0, 16);
        prepare(1003);
        reset_heard();
        dma.start(channel).unwrap();
        wait_for_complete();
        wait_until("idle", || !dma.status(channel).unwrap().busy);
        dest_for_cpu();
        assert_copied(1003, 0, 0, 64);
        dma.release_channel(channel).unwrap();
    }

    fn a_null_address_is_a_bus_fault_as_it_would_be() {
        let dma = controller("emul0");
        let channel = dma.request_channel(None).unwrap();
        reset_heard();
        let block = [Block::new(0, dest_address(0), 64)];
        // SAFETY: the controller refuses it, in a way that's what's being tested.
        unsafe { dma.configure(channel, &Config::memory_to_memory(&block).callback(listen, ARG)).unwrap() };
        dma.start(channel).unwrap();
        wait_until("the fault", || HEARD.errors.load(SeqCst) > 0);
        assert_eq!(HEARD.last_error_is_bus.load(SeqCst), 1);
        dma.release_channel(channel).unwrap();
    }

    fn stopped_half_way_it_really_stops() {
        let dma = controller("emul0");
        let channel = dma.request_channel(None).unwrap();
        prepare(1004);
        reset_heard();
        ENGINE.hardware().hold_after(channel, 128);
        let block = [Block::new(source_address(0), dest_address(0), 256.min(BUFFER))];
        // SAFETY: this test's own memory, got ready by `prepare`.
        unsafe { dma.configure(channel, &Config::memory_to_memory(&block).callback(listen, ARG)).unwrap() };
        dma.start(channel).unwrap();
        wait_until("it getting that far", || ENGINE.hardware().moved(channel) == 128);
        let status = dma.status(channel).unwrap();
        assert!(status.busy);
        assert_eq!(status.state, State::Running);
        assert_eq!(status.pending, 128);
        dma.stop(channel).unwrap();
        wait_until("idle", || !dma.status(channel).unwrap().busy);
        assert_eq!(dma.status(channel).unwrap().state, State::Stopped);
        hermes::time::sleep(5);
        assert_eq!(ENGINE.hardware().moved(channel), 128);
        assert_eq!(HEARD.completes.load(SeqCst), 0, "stopped, not completed");
        dest_for_cpu();
        assert_copied(1004, 0, 0, 128);
        dma.release_channel(channel).unwrap();
    }

    fn suspended_it_does_not_go_on_to_the_next_block_until_resumed() {
        let dma = controller("emul0");
        let channel = dma.request_channel(None).unwrap();
        prepare(1005);
        reset_heard();
        let blocks = [
            Block::new(source_address(0), dest_address(0), 32),
            Block::new(source_address(32), dest_address(32), 32),
        ];
        ENGINE.hardware().hold_after(channel, 16);
        // SAFETY: this test's own memory, got ready by `prepare`.
        unsafe { dma.configure(channel, &Config::memory_to_memory(&blocks).callback(listen, ARG).notify(Notify::EachBlock)).unwrap() };
        dma.start(channel).unwrap();
        wait_until("it getting that far", || ENGINE.hardware().moved(channel) == 16);
        dma.suspend(channel).unwrap();
        assert_eq!(dma.status(channel).unwrap().state, State::Suspended);
        ENGINE.hardware().let_go(channel);
        wait_until("the first block", || HEARD.blocks.load(SeqCst) == 1);
        wait_until("it not moving", || !dma.status(channel).unwrap().busy);
        hermes::time::sleep(5);
        assert_eq!(dma.status(channel).unwrap().state, State::Suspended);
        assert_eq!(HEARD.completes.load(SeqCst), 0);
        dest_for_cpu();
        assert_eq!(dest_byte(32), UNTOUCHED, "the second hasn't started");
        cache::dma_sync_for_device(dest_base(), BUFFER, DmaDirection::FromDevice).unwrap();
        dma.resume(channel).unwrap();
        wait_for_complete();
        wait_until("idle", || !dma.status(channel).unwrap().busy);
        dest_for_cpu();
        assert_copied(1005, 0, 0, 64);
        dma.release_channel(channel).unwrap();
    }

    fn owned_buffers_come_back_with_what_was_written() {
        // SAFETY: only this test takes these, and it's only run the once.
        let (source, dest) = unsafe { (&mut (*OWNED_SOURCE.0.get()).value, &mut (*OWNED_DEST.0.get()).value) };
        for (at, byte) in source.iter_mut().enumerate() {
            *byte = pattern(1006, at);
        }
        dest.fill(UNTOUCHED);
        let (source, dest) = owned_transfer(controller("emul0"), &*source, dest);
        assert_eq!(source, &*dest);
    }

    fn cancelling_stops_the_device_before_handing_back() {
        let dma = controller("emul0");
        let channel = Channel::request(dma).unwrap();
        let number = channel.number();
        ENGINE.hardware().hold_after(number, 32);
        static mut TAKEN: DmaAligned<[u8; 128]> = DmaAligned::new([0; 128]);
        static mut TAKEN_DEST: DmaAligned<[u8; 128]> = DmaAligned::new([0; 128]);
        // SAFETY: only this test takes these, and it's only run the once.
        let (source, dest) = unsafe { (&mut *(&raw mut TAKEN), &mut *(&raw mut TAKEN_DEST)) };
        source.value.fill(0xee);
        dest.value.fill(UNTOUCHED);
        let transfer = channel.transfer(&*source, dest, Options::new()).ok().unwrap();
        wait_until("it getting that far", || ENGINE.hardware().moved(number) == 32);
        assert!(!transfer.is_done());
        let finished = transfer.cancel();
        assert_eq!(finished.result, Err(DmaError::Stopped));
        assert!(!ENGINE.hardware().is_busy_now(number));
        assert!(finished.dest.value[..32].iter().all(|&b| b == 0xee));
        assert!(finished.dest.value[32..].iter().all(|&b| b == UNTOUCHED));
    }

    fn a_transfer_dropped_stops_the_device_and_gives_the_channel_back() {
        let dma = controller("emul1");
        let channel = Channel::request(dma).unwrap();
        let number = channel.number();
        static mut SOURCE: DmaAligned<[u8; 128]> = DmaAligned::new([0xcc; 128]);
        static mut DEST: DmaAligned<[u8; 128]> = DmaAligned::new([0; 128]);
        // SAFETY: only this test takes these, and it's only run the once.
        let (source, dest) = unsafe { (&*(&raw const SOURCE), &mut *(&raw mut DEST)) };
        hermes_drivers::dma::emul::emul1::CONTROLLER.hardware().hold_after(number, 16);
        let transfer = channel.transfer(source, dest, Options::new()).ok().unwrap();
        wait_until("it getting that far", || hermes_drivers::dma::emul::emul1::CONTROLLER.hardware().moved(number) == 16);
        drop(transfer);
        assert_eq!(dma.request_channel(None), Ok(number), "it's free again, as the lowest");
        assert_eq!(dma.status(number).unwrap().busy, false);
        dma.release_channel(number).unwrap();
    }

    fn a_refused_transfer_gives_everything_back() {
        static mut SOURCE: DmaAligned<[u8; 128]> = DmaAligned::new([0; 128]);
        static mut DEST: DmaAligned<[u8; 64]> = DmaAligned::new([0; 64]);
        let channel = Channel::request(controller("emul0")).unwrap();
        // SAFETY: only this test takes these, and it's only run the once.
        let (source, dest) = unsafe { (&*(&raw const SOURCE), &mut *(&raw mut DEST)) };
        let refused = channel.transfer(source, dest, Options::new()).err().unwrap();
        assert_eq!(refused.error, DmaError::Invalid(Invalid::BlockTooLarge));
        // The channel's the caller's still, and works.
        assert_eq!(refused.source.value.len(), 128);
        assert_eq!(refused.dest.value.len(), 64);
        assert_eq!(refused.channel.number(), 0);
    }

    fn a_copy_of_what_is_on_a_stack() {
        let mut channel = Channel::request(controller("emul0")).unwrap();
        let mut source = DmaAligned::new([0u8; 64]);
        let mut dest = DmaAligned::new([UNTOUCHED; 64]);
        for (at, byte) in source.value.iter_mut().enumerate() {
            *byte = pattern(1007, at);
        }
        channel.copy(&source.value, &mut dest.value).unwrap();
        assert_eq!(source.value, dest.value);
    }

    fn a_scope_on_a_stack_can_not_end_with_the_device_still_at_it() {
        let mut channel = Channel::request(controller("emul0")).unwrap();
        let number = channel.number();
        let source = DmaAligned::new([0xabu8; 64]);
        let mut dest = DmaAligned::new([UNTOUCHED; 64]);
        ENGINE.hardware().hold_after(number, 16);
        channel.scope(|scope| {
            let transfer = scope.start(&source.value, &mut dest.value).unwrap();
            wait_until("it getting that far", || ENGINE.hardware().moved(number) == 16);
            // The handle's gone, and nothing's going to drop it: what makes this sound is the scope.
            core::mem::forget(transfer);
        });
        assert!(!ENGINE.hardware().is_busy_now(number));
        assert!(dest.value[..16].iter().all(|&b| b == 0xab));
        assert!(dest.value[16..].iter().all(|&b| b == UNTOUCHED));
    }

    fn a_scope_can_wait_for_several() {
        let mut channel = Channel::request(controller("emul0")).unwrap();
        let source = DmaAligned::new([0x11u8; 64]);
        let mut first = DmaAligned::new([0u8; 64]);
        let mut second = DmaAligned::new([0u8; 64]);
        channel.scope(|scope| {
            scope.start(&source.value, &mut first.value).unwrap().wait().unwrap();
            scope.start(&source.value, &mut second.value).unwrap().wait().unwrap();
        });
        assert_eq!(first.value, source.value);
        assert_eq!(second.value, source.value);
    }

    fn a_status_is_of_the_channel_asked_about() {
        let dma = controller("emul0");
        let a = dma.request_channel(None).unwrap();
        let b = dma.request_channel(None).unwrap();
        prepare(1008);
        reset_heard();
        ENGINE.hardware().hold_after(a, 8);
        let block = [Block::new(source_address(0), dest_address(0), 32)];
        // SAFETY: this test's own memory, got ready by `prepare`.
        unsafe { dma.configure(a, &Config::memory_to_memory(&block).callback(listen, ARG)).unwrap() };
        dma.start(a).unwrap();
        wait_until("it getting that far", || ENGINE.hardware().moved(a) == 8);
        assert!(dma.status(a).unwrap().busy);
        assert!(!dma.status(b).unwrap().busy);
        assert_eq!(dma.status(b).unwrap().state, State::Idle);
        dma.stop(a).unwrap();
        wait_until("idle", || !dma.status(a).unwrap().busy);
        dma.release_channel(a).unwrap();
        dma.release_channel(b).unwrap();
    }

    fn release_stops_what_is_running() {
        let dma = controller("emul0");
        let channel = dma.request_channel(None).unwrap();
        prepare(1009);
        ENGINE.hardware().hold_after(channel, 8);
        let block = [Block::new(source_address(0), dest_address(0), 32)];
        // SAFETY: this test's own memory, got ready by `prepare`.
        unsafe { dma.configure(channel, &Config::memory_to_memory(&block)).unwrap() };
        dma.start(channel).unwrap();
        wait_until("it getting that far", || ENGINE.hardware().moved(channel) == 8);
        // It's still the caller's until the device says it's finished.
        wait_until("release", || dma.release_channel(channel).is_ok());
        assert_eq!(dma.status(channel), Err(DmaError::NotRequested));
    }

    fn a_shared_line_is_refused_only_where_it_counts() {
        static mut LINES: DmaAligned<[u8; 128]> = DmaAligned::new([0; 128]);
        static SOURCE: [u8; 32] = [7; 32];
        // SAFETY: only this test takes these, and it's only run the once.
        let lines = unsafe { &mut *(&raw mut LINES) };
        // Off the start of a line, and off the end of another, if there are lines.
        let shared = &mut lines.value[1..33];
        let channel = Channel::request(controller("emul0")).unwrap();
        match channel.transfer(&SOURCE, shared, Options::new()) {
            Ok(transfer) => {
                assert!(!cache::dma_needs_maintenance(), "a shared line should be refused here");
                let finished = transfer.wait();
                finished.result.unwrap();
                assert_eq!(*finished.dest, SOURCE[..]);
            }
            Err(refused) => {
                assert!(cache::dma_needs_maintenance());
                assert_eq!(refused.error, DmaError::SharedCacheLine);
            }
        }
    }

    fn a_shared_line_as_a_source_is_fine() {
        static mut LINES: DmaAligned<[u8; 128]> = DmaAligned::new([9; 128]);
        static mut DEST: DmaAligned<[u8; 64]> = DmaAligned::new([0; 64]);
        // SAFETY: only this test takes these, and it's only run the once.
        let (lines, dest) = unsafe { (&*(&raw const LINES), &mut *(&raw mut DEST)) };
        let channel = Channel::request(controller("emul0")).unwrap();
        let transfer = channel.transfer(&lines.value[1..65], dest, Options::new()).ok().unwrap();
        let finished = transfer.wait();
        finished.result.unwrap();
        assert_eq!(finished.dest.value, [9; 64]);
    }
}

// Requests and releases from threads at the same time, which only come out with what's right if each is
// only given what no other has.
const ROUNDS: u32 = if hermes_config::ARMV6_M { 5 } else { 30 };
static IN_USE: [AtomicU32; 4] = [const { AtomicU32::new(0) }; 4];
static COPIES: AtomicU32 = AtomicU32::new(0);
static OVERLAPS: AtomicU32 = AtomicU32::new(0);

fn hammer() {
    let dma = controller("emul0");
    for round in 0..ROUNDS {
        let channel = loop {
            match dma.request_channel(None) {
                Ok(channel) => break channel,
                Err(DmaError::NoChannel) => hermes::time::sleep(1),
                Err(other) => panic!("{other:?}"),
            }
        };
        if IN_USE[channel as usize].fetch_add(1, SeqCst) != 0 {
            OVERLAPS.fetch_add(1, SeqCst);
        }
        let source = DmaAligned::new([round as u8; 64]);
        let mut dest = DmaAligned::new([!(round as u8); 64]);
        let block = [Block::new(device_address(source.value.as_ptr() as usize), device_address(dest.value.as_mut_ptr() as usize), 64)];
        cache::dma_sync_for_device(source.value.as_ptr(), 64, DmaDirection::ToDevice).unwrap();
        cache::dma_sync_for_device(dest.value.as_ptr(), 64, DmaDirection::FromDevice).unwrap();
        // SAFETY: on this stack, until the end of this round, and it waits.
        unsafe { dma.configure(channel, &Config::memory_to_memory(&block)).unwrap() };
        dma.start(channel).unwrap();
        while dma.status(channel).unwrap().busy {
            hermes::time::sleep(1);
        }
        // SAFETY: as above, and it's finished.
        unsafe { cache::dma_sync_for_cpu(dest.value.as_mut_ptr(), 64, DmaDirection::FromDevice).unwrap() };
        assert_eq!(dest.value, source.value);
        COPIES.fetch_add(1, SeqCst);
        IN_USE[channel as usize].fetch_sub(1, SeqCst);
        dma.release_channel(channel).unwrap();
    }
}

const HAMMER_STACK: usize = if hermes_config::ARMV6_M { 1024 } else { 4096 };
/// A Cortex-M0 only has room for the first few.
const LATER_STACK: usize = if hermes_config::ARMV6_M { 64 } else { 4096 };

hermes::thread!(T0, stack = HAMMER_STACK, priority = 12, hammer);
hermes::thread!(T1, stack = HAMMER_STACK, priority = 12, hammer);
hermes::thread!(T2, stack = HAMMER_STACK, priority = 12, hammer);
hermes::thread!(T3, stack = LATER_STACK, priority = 12, hammer);
hermes::thread!(T4, stack = LATER_STACK, priority = 12, hammer);
hermes::thread!(T5, stack = LATER_STACK, priority = 12, hammer);

hermes::ktest! {
    fn channels_from_many_threads_go_to_one_at_a_time() {
        // More threads than channels in the first controller there's a look at.
        let all = [&T0, &T1, &T2, &T3, &T4, &T5];
        let threads = if hermes_config::ARMV6_M { &all[..3] } else { &all[..] };
        for thread in threads {
            thread.start();
        }
        for thread in threads {
            thread.join();
        }
        assert_eq!(COPIES.load(SeqCst), threads.len() as u32 * ROUNDS);
        assert_eq!(OVERLAPS.load(SeqCst), 0);
    }
}

hermes::ktest_main!("dma_emul");
