//! ARM's PL081, the four of them on an MPS2 of TrustZone's kind, under QEMU's model. It does everything in the one
//! write that starts it, so nothing can be seen partway. It reports nothing about the bus at all, so there's no
//! way to its error interrupt: nothing sets the status that drives it. There's a security controller on
//! its bus, which is tested here for what it does on QEMU, and that's not as much as on a real one.
#![no_std]
#![no_main]
#![allow(dead_code)]

include!("common.rs");

const NAMES: [&str; 4] = ["dma0", "dma1", "dma2", "dma3"];

/// The SSE-200's secure control, at its Secure address.
const SECCTL: usize = 0x5008_0000;
const SECRESPCFG: usize = SECCTL + 0x10;
const SECMSCINTSTAT: usize = SECCTL + 0x30;
const NSMSCEXP: usize = SECCTL + 0xd0;
/// The first controller's security controller. They start at bit 16 in each of those registers.
const MSC0: u32 = 1 << 16;
/// Where memory is for a Non-secure master, one bit away.
const NONSECURE_ALIAS: u64 = 0x1000_0000;

fn register(address: usize) -> u32 {
    // SAFETY: registers of this machine, for what this test's using them for.
    unsafe { (address as *const u32).read_volatile() }
}

fn set_register(address: usize, value: u32) {
    // SAFETY: as above.
    unsafe { (address as *mut u32).write_volatile(value) }
}

hermes::ktest! {
    fn all_four_are_there_with_what_their_id_says() {
        for name in NAMES {
            assert_eq!(channels_of(controller(name)), 2, "{name}");
        }
    }

    fn bytes_of_every_size_and_alignment() {
        patterns_by_size_and_alignment(controller("dma0"), 1);
    }

    fn halfwords_of_every_size_and_alignment() {
        patterns_by_size_and_alignment(controller("dma1"), 2);
    }

    fn words_of_every_size_and_alignment() {
        patterns_by_size_and_alignment(controller("dma2"), 4);
    }

    fn sizes_and_bursts() {
        data_sizes_and_bursts(controller("dma0"), &[1, 4, 8, 16, 256]);
    }

    fn every_channel_of_every_one() {
        for name in NAMES {
            every_channel(controller(name));
        }
    }

    fn a_chain_of_linked_list_items() {
        chain_at_end(controller("dma0"));
    }

    fn a_chain_told_of_each_block() {
        chain_each_block(controller("dma0"));
    }

    fn a_block_too_big_for_one_control_word_is_several_items() {
        let dma = controller("dma0");
        let channel = dma.request_channel(None).unwrap();
        prepare(100);
        // A control word says 4095 at most, so this takes two.
        let block = [Block::new(source_address(0), dest_address(0), 4096 + 100)];
        raw_copy(dma, channel, Config::memory_to_memory(&block));
        assert_copied(100, 0, 0, 4196);
        dma.release_channel(channel).unwrap();
    }

    fn reloading() {
        reload(controller("dma0"));
    }

    fn what_is_refused() {
        refusals(controller("dma0"));
    }

    fn stopping_from_a_callback() {
        static API: DmaRef = &hermes_drivers::dma::pl08x::soc_dma_50110000::CONTROLLER;
        stop_part_way(&API);
    }

    fn the_safe_ways() {
        safe_ways(controller("dma3"));
    }

    fn two_at_once() {
        two_channels(controller("dma1"));
    }

    fn going_round() {
        static API: DmaRef = &hermes_drivers::dma::pl08x::soc_dma_50110000::CONTROLLER;
        cyclic(&API);
    }

    // Nothing raises a peripheral's request line in QEMU. So a paced channel sits there, and it's not faked by
    // anything: there's no way to run such a thing here. What it shows is that it's not moved and can be stopped.
    fn a_transfer_a_peripheral_paces_never_moves_as_nothing_asks_it_to() {
        let dma = controller("dma2");
        let channel = dma.request_channel(None).unwrap();
        prepare(101);
        reset_heard();
        let block = [Block::new(source_address(0), dest_address(0), 16)];
        let config = Config::new(hermes::dma::Direction::MemoryToPeripheral, &block).slot(3).callback(listen, ARG);
        // SAFETY: this test's own memory, got ready by `prepare`.
        unsafe { dma.configure(channel, &config).unwrap() };
        dma.start(channel).unwrap();
        hermes::time::sleep(20);
        assert!(dma.status(channel).unwrap().busy, "still waiting");
        assert_eq!(HEARD.completes.load(SeqCst), 0);
        dma.stop(channel).unwrap();
        wait_until("idle", || !dma.status(channel).unwrap().busy);
        dest_for_cpu();
        assert_eq!(dest_byte(0), UNTOUCHED);
        dma.release_channel(channel).unwrap();
    }

    // A master that's told it's Non-secure, going for Secure memory, is what a security controller's for, and
    // nothing gets through. A real one could then answer with an error and an interrupt, if SECRESPCFG says, and
    // that register does nothing to QEMU's expansion MSCs here: `armsse` takes the value of its output for its
    // forwarder at realize, before the machine has connected it. So it's read as zero and written nowhere, and
    // nothing's told. The PL081 model wouldn't care if it were. This holds to that, so as to notice if it changes.
    fn the_security_controller_stops_a_non_secure_master_and_on_qemu_says_nothing() {
        let dma = controller("dma0");
        let channel = dma.request_channel(None).unwrap();
        prepare(102);
        assert_eq!(register(SECMSCINTSTAT) & MSC0, 0);
        set_register(SECRESPCFG, 1);
        set_register(NSMSCEXP, MSC0);
        let block = [Block::new(source_address(0), dest_address(0), 16)];
        raw_copy(dma, channel, Config::memory_to_memory(&block));
        assert_eq!(HEARD.completes.load(SeqCst), 1, "the model says it's done");
        assert_eq!(HEARD.errors.load(SeqCst), 0, "and that it went well");
        assert_eq!(dest_byte(0), UNTOUCHED, "and nothing got there");
        assert_eq!(dest_byte(15), UNTOUCHED);
        assert_eq!(register(SECMSCINTSTAT) & MSC0, 0);
        // Only that controller's filter was changed, and only that one's master minds.
        let other = controller("dma1");
        let channel_1 = other.request_channel(None).unwrap();
        prepare(103);
        raw_copy(other, channel_1, Config::memory_to_memory(&block));
        assert_copied(103, 0, 0, 16);
        other.release_channel(channel_1).unwrap();
        set_register(NSMSCEXP, 0);
        set_register(SECRESPCFG, 0);
        // And it's back to as it was.
        prepare(104);
        raw_copy(dma, channel, Config::memory_to_memory(&block));
        assert_copied(104, 0, 0, 16);
        dma.release_channel(channel).unwrap();
    }

    // A Non-secure transaction to memory the memory protection controller says is Secure, by way of the other alias:
    // neither end says that's wrong, as it's read as zero and written to nowhere. Nothing reaches memory.
    fn a_secure_master_at_the_non_secure_alias_does_not_get_through() {
        let dma = controller("dma0");
        let channel = dma.request_channel(None).unwrap();
        prepare(105);
        let block = [Block::new(source_address(0), dest_address(0) - NONSECURE_ALIAS, 16)];
        raw_copy(dma, channel, Config::memory_to_memory(&block));
        assert_eq!(dest_byte(0), UNTOUCHED);
        assert_eq!(dest_byte(15), UNTOUCHED);
        dma.release_channel(channel).unwrap();
    }
}

hermes::ktest_main!("dma_pl08x");
