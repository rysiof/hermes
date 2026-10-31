//! SiFive's PDMA, under QEMU's model on `sifive_u`: all four channels, and chains by way of its
//! interrupt, as it has no way to run one by itself.
#![no_std]
#![no_main]
#![allow(dead_code)]

include!("common.rs");

use hermes_drivers::dma::pdma::soc_dma_3000000::CONTROLLER;

fn dma() -> DmaRef {
    controller("dma0")
}

hermes::ktest! {
    fn it_is_there_with_all_its_channels() {
        assert_eq!(channels_of(dma()), 4);
    }

    fn bytes_of_every_size_and_alignment() {
        patterns_by_size_and_alignment(dma(), 1);
    }

    fn doublewords_of_every_size_and_alignment() {
        patterns_by_size_and_alignment(dma(), 8);
    }

    fn sizes_and_bursts() {
        data_sizes_and_bursts(dma(), &[1, 2, 4, 8, 16, 32, 64]);
    }

    fn every_channel_has_its_own_line() {
        every_channel(dma());
    }

    // QEMU's PLIC takes an edge, so a line left high wouldn't show: it's the register that says.
    fn finishing_clears_the_status_that_raises_the_line() {
        let dma = dma();
        let channel = dma.request_channel(None).unwrap();
        prepare(402);
        let block = [Block::new(source_address(0), dest_address(0), 16)];
        raw_copy(dma, channel, Config::memory_to_memory(&block));
        const CONTROL_0: usize = 0x300_0000;
        // SAFETY: a register of this channel, with no effect from reading it.
        let control = unsafe { ((CONTROL_0 + channel as usize * 0x1000) as *const u32).read_volatile() };
        assert_eq!(control >> 30, 0, "neither done nor error");
        assert_eq!(control & 1, 1, "still claimed");
        dma.release_channel(channel).unwrap();
    }

    fn a_chain_a_block_at_a_time_from_the_interrupt() {
        chain_at_end(dma());
    }

    fn a_chain_told_of_each_block() {
        chain_each_block(dma());
    }

    fn reloading() {
        reload(dma());
    }

    fn what_is_refused() {
        refusals(dma());
    }

    fn stopping_from_a_callback() {
        static API: DmaRef = &CONTROLLER;
        stop_part_way(&API);
    }

    fn the_safe_ways() {
        safe_ways(controller("dma0"));
    }

    fn two_at_once() {
        two_channels(dma());
    }

    fn going_round() {
        static API: DmaRef = &CONTROLLER;
        cyclic(&API);
    }

    // The one failure its model has: a read and a write size that differ. It's the error line, not the done
    // line, that says so.
    fn a_device_saying_it_cannot_reaches_the_callback() {
        let dma = dma();
        let channel = dma.request_channel(None).unwrap();
        prepare(400);
        reset_heard();
        let block = [Block::new(source_address(0), dest_address(0), 16)];
        let mut config = Config::memory_to_memory(&block).callback(listen, ARG);
        config.dest_burst = 2;
        // SAFETY: this test's own memory, got ready by `prepare`.
        unsafe { dma.configure(channel, &config).unwrap() };
        dma.start(channel).unwrap();
        wait_until("the failure", || HEARD.errors.load(SeqCst) > 0);
        assert_eq!(HEARD.completes.load(SeqCst), 0);
        wait_until("idle", || !dma.status(channel).unwrap().busy);
        assert!(matches!(dma.status(channel).unwrap().state, State::Failed(DmaError::Fault(_))));
        dest_for_cpu();
        assert_eq!(dest_byte(0), UNTOUCHED);
        // It's fine after that.
        prepare(401);
        raw_copy(dma, channel, Config::memory_to_memory(&block));
        assert_copied(401, 0, 0, 16);
        dma.release_channel(channel).unwrap();
    }

    fn only_memory_to_memory_as_it_has_no_way_of_being_paced() {
        let dma = dma();
        let channel = dma.request_channel(None).unwrap();
        let block = [Block::new(source_address(0), dest_address(0), 16)];
        let config = Config::new(hermes::dma::Direction::MemoryToPeripheral, &block);
        // SAFETY: refused.
        let refused = unsafe { dma.configure(channel, &config) };
        assert_eq!(refused, Err(DmaError::Invalid(Invalid::Direction)));
        dma.release_channel(channel).unwrap();
    }
}

hermes::ktest_main!("dma_pdma");
