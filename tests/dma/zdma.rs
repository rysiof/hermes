//! Xilinx's ZDMA, under QEMU's model on a ZynqMP: both sets of eight channels, as simple transfers and with
//! descriptors in memory. It's all done by the time the write that starts it returns.
#![no_std]
#![no_main]
#![allow(dead_code)]

include!("common.rs");

use hermes_drivers::dma::zdma::soc_dma_fd500000::CONTROLLER;

static LAST_FAULT: AtomicU32 = AtomicU32::new(0);

fn listen_for_fault(arg: usize, channel: u32, event: Event) {
    if let Event::Error(DmaError::Fault(code)) = event {
        LAST_FAULT.store(code, SeqCst);
    }
    listen(arg, channel, event);
}

/// In the interrupt status: a source descriptor that couldn't be read.
const AXI_READ_SOURCE_DESCRIPTOR: u32 = 1 << 6;

hermes::ktest! {
    fn both_are_there_with_all_their_channels() {
        assert_eq!(channels_of(controller("dma0")), 8);
        assert_eq!(channels_of(controller("dma1")), 8);
    }

    fn the_wide_and_the_narrow_have_their_own_sizes() {
        assert_eq!(controller("dma0").capabilities().data_sizes, 0b1_1111);
        assert_eq!(controller("dma1").capabilities().data_sizes, 0b1111);
    }

    fn bytes_of_every_size_and_alignment() {
        patterns_by_size_and_alignment(controller("dma0"), 1);
    }

    fn words_of_every_size_and_alignment() {
        patterns_by_size_and_alignment(controller("dma1"), 4);
    }

    fn sizes_and_bursts() {
        data_sizes_and_bursts(controller("dma0"), &[1, 2, 7, 16]);
        data_sizes_and_bursts(controller("dma1"), &[1, 16]);
    }

    fn every_channel_of_each() {
        every_channel(controller("dma0"));
        every_channel(controller("dma1"));
    }

    fn a_chain_of_descriptors() {
        chain_at_end(controller("dma0"));
        chain_at_end(controller("dma1"));
    }

    fn a_chain_told_of_each_block() {
        chain_each_block(controller("dma0"));
    }

    fn reloading() {
        reload(controller("dma0"));
    }

    fn what_is_refused() {
        refusals(controller("dma0"));
    }

    fn stopping_from_a_callback() {
        static API: DmaRef = &CONTROLLER;
        stop_part_way(&API);
    }

    fn the_safe_ways() {
        safe_ways(controller("dma1"));
    }

    fn two_at_once() {
        two_channels(controller("dma0"));
    }

    fn going_round() {
        static API: DmaRef = &CONTROLLER;
        cyclic(&API);
    }

    // The one failure its model has: descriptors in the wrong place, which it won't read.
    fn a_device_saying_it_cannot_reaches_the_callback() {
        let dma = controller("dma0");
        let channel = dma.request_channel(None).unwrap();
        prepare(300);
        reset_heard();
        LAST_FAULT.store(0, SeqCst);
        let blocks = [
            Block::new(source_address(0), dest_address(0), 16),
            Block::new(source_address(16), dest_address(16), 16),
        ];
        CONTROLLER.hardware().misalign_next_chain(channel);
        // SAFETY: this test's own memory, got ready by `prepare`.
        unsafe { dma.configure(channel, &Config::memory_to_memory(&blocks).callback(listen_for_fault, ARG)).unwrap() };
        dma.start(channel).unwrap();
        wait_until("the failure", || HEARD.errors.load(SeqCst) > 0);
        assert_eq!(LAST_FAULT.load(SeqCst) & AXI_READ_SOURCE_DESCRIPTOR, AXI_READ_SOURCE_DESCRIPTOR);
        assert_eq!(HEARD.completes.load(SeqCst), 0);
        wait_until("idle", || !dma.status(channel).unwrap().busy);
        dest_for_cpu();
        assert_eq!(dest_byte(0), UNTOUCHED);
        // It's fine after that.
        prepare(301);
        raw_copy(dma, channel, Config::memory_to_memory(&blocks));
        assert_copied(301, 0, 0, 32);
        dma.release_channel(channel).unwrap();
    }
}

hermes::ktest_main!("dma_zdma");
