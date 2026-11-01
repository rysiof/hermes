//! ARM's PL330, under QEMU's model on a Zynq, by programs from `hermes_kcore::dma::pl330`'s assembler. Every channel
//! does each thing, as each has its own event line and each runs its own program. A program's one
//! way for it to report something going wrong, and there's no way to it from the bus.
#![no_std]
#![no_main]
#![allow(dead_code)]

include!("common.rs");

use hermes_drivers::dma::pl330::soc_dma_f8003000::CONTROLLER;
use hermes_kcore::dma::pl330::Assembler;
use hermes_kcore::dma::{Adjust, Direction};

const UART1: usize = 0xe000_1000;
const UART_CR: usize = UART1;
const UART_MR: usize = UART1 + 0x04;
const UART_SR: usize = UART1 + 0x2c;
const UART_FIFO: u64 = 0xe000_1030;
const CR_RX_EN: u32 = 1 << 2;
const CR_TX_EN: u32 = 1 << 4;
const MR_LOCAL_LOOPBACK: u32 = 0x20 | 2 << 8;
const SR_RX_EMPTY: u32 = 1 << 1;
const FAULT_UNDEFINED: u32 = 1 << 0;
const FAULT_OPERAND: u32 = 1 << 1;

fn register(address: usize) -> u32 {
    // SAFETY: registers of this machine, and nothing else is using the second UART.
    unsafe { (address as *const u32).read_volatile() }
}

fn set_register(address: usize, value: u32) {
    // SAFETY: as above.
    unsafe { (address as *mut u32).write_volatile(value) }
}

static LAST_FAULT: AtomicU32 = AtomicU32::new(0);

fn listen_for_fault(arg: usize, channel: u32, event: Event) {
    if let Event::Error(DmaError::Fault(code)) = event {
        LAST_FAULT.store(code, SeqCst);
    }
    listen(arg, channel, event);
}

fn dma() -> DmaRef {
    controller("dma0")
}

hermes::ktest! {
    fn it_is_there_with_all_its_channels() {
        assert_eq!(channels_of(dma()), 8);
    }

    fn bytes_of_every_size_and_alignment() {
        patterns_by_size_and_alignment(dma(), 1);
    }

    fn halfwords_of_every_size_and_alignment() {
        patterns_by_size_and_alignment(dma(), 2);
    }

    fn words_of_every_size_and_alignment() {
        patterns_by_size_and_alignment(dma(), 4);
    }

    fn doublewords_of_every_size_and_alignment() {
        patterns_by_size_and_alignment(dma(), 8);
    }

    fn sizes_and_bursts() {
        data_sizes_and_bursts(dma(), &[1, 2, 3, 4, 8, 15, 16]);
    }

    fn every_channel_with_its_own_event() {
        every_channel(dma());
    }

    fn a_chain_in_one_program() {
        chain_at_end(dma());
    }

    fn a_chain_told_of_each_block() {
        chain_each_block(dma());
    }

    fn a_block_too_big_for_one_loop() {
        let dma = dma();
        let channel = dma.request_channel(None).unwrap();
        prepare(200);
        // More than 256 bursts, of one byte: it takes both loop counters.
        let block = [Block::new(source_address(0), dest_address(0), 5000)];
        raw_copy(dma, channel, Config::memory_to_memory(&block));
        assert_copied(200, 0, 0, 5000);
        dma.release_channel(channel).unwrap();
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

    // What's asked for here isn't on the machine, but the devicetree says it is, so it's asked. It's
    // the channel's program that finds out, and that's the abort line, and then a callback told why.
    fn a_program_that_faults_reaches_the_callback() {
        let dma = dma();
        let channel = dma.request_channel(None).unwrap();
        prepare(201);
        reset_heard();
        LAST_FAULT.store(0, SeqCst);
        let block = [Block::new(source_address(0), UART_FIFO, 4).adjust(Adjust::Increment, Adjust::Fixed)];
        let config = Config::new(Direction::MemoryToPeripheral, &block).slot(15).callback(listen_for_fault, ARG);
        // SAFETY: it's faulted before it moves anything, as what's being tested.
        unsafe { dma.configure(channel, &config).unwrap() };
        dma.start(channel).unwrap();
        wait_until("the fault", || HEARD.errors.load(SeqCst) > 0);
        assert_eq!(HEARD.completes.load(SeqCst), 0);
        assert_eq!(LAST_FAULT.load(SeqCst), FAULT_OPERAND);
        wait_until("idle", || !dma.status(channel).unwrap().busy);
        assert_eq!(dma.status(channel).unwrap().state, State::Failed(DmaError::Fault(FAULT_OPERAND)));
        // It's been killed, which is the only way out of that, so the channel's fine.
        prepare(202);
        let block = [Block::new(source_address(0), dest_address(0), 16)];
        raw_copy(dma, channel, Config::memory_to_memory(&block));
        assert_copied(202, 0, 0, 16);
        dma.release_channel(channel).unwrap();
    }

    // An instruction that isn't one.
    fn an_undefined_instruction_faults() {
        let dma = dma();
        let channel = dma.request_channel(None).unwrap();
        reset_heard();
        LAST_FAULT.store(0, SeqCst);
        let block = [Block::new(source_address(0), dest_address(0), 4)];
        let config = Config::memory_to_memory(&block).callback(listen_for_fault, ARG);
        // SAFETY: this test's own memory, and it's a program that faults that gets run.
        unsafe { dma.configure(channel, &config).unwrap() };
        // An undefined instruction is what QEMU makes of this.
        CONTROLLER.hardware().replace_next_program(&[0xff]);
        dma.start(channel).unwrap();
        wait_until("the fault", || HEARD.errors.load(SeqCst) > 0);
        assert_eq!(LAST_FAULT.load(SeqCst), FAULT_UNDEFINED);
        dma.release_channel(channel).unwrap();
    }

    // A fault with nothing configured has nobody to tell, and the channel still has to come out of it.
    fn a_fault_nobody_asked_for_still_gets_killed() {
        let dma = dma();
        let channel = dma.request_channel(None).unwrap();
        CONTROLLER.hardware().run_program(channel, &[0xff]);
        wait_until("it stopping", || !dma.status(channel).unwrap().busy);
        dma.release_channel(channel).unwrap();
    }

    // Hand-assembled, it runs just the same.
    fn a_program_written_by_hand() {
        let dma = dma();
        let channel = dma.request_channel(None).unwrap();
        prepare(203);
        reset_heard();
        let mut code = [0u8; 64];
        let mut asm = Assembler::new(&mut code);
        asm.mov(hermes_kcore::dma::pl330::Reg::Source, source_address(0) as u32).unwrap();
        asm.mov(hermes_kcore::dma::pl330::Reg::Dest, dest_address(0) as u32).unwrap();
        // One byte at a time, both ways, going up.
        asm.mov(hermes_kcore::dma::pl330::Reg::Control, 1 | 1 << 14).unwrap();
        asm.loop_start(0, 32).unwrap();
        asm.load(hermes_kcore::dma::pl330::Condition::Always).unwrap();
        asm.store(hermes_kcore::dma::pl330::Condition::Always).unwrap();
        asm.loop_end(0).unwrap();
        asm.write_barrier().unwrap();
        asm.end().unwrap();
        let length = asm.len();
        CONTROLLER.hardware().run_program(channel, &code[..length]);
        wait_until("it stopping", || !dma.status(channel).unwrap().busy);
        dest_for_cpu();
        assert_copied(203, 0, 0, 32);
        dma.release_channel(channel).unwrap();
    }

    // To a real peripheral, and back: the second UART, in its own loopback, whose FIFO's address stays the same.
    // It has no request lines to the DMA controller on this machine, so nothing paces this. What's written
    // fits its FIFO, of 16 bytes in QEMU, as otherwise nothing would stop it being lost. See `docs/DESIGN.md`.
    fn to_and_from_the_fifo_of_a_real_peripheral() {
        set_register(UART_CR, CR_RX_EN | CR_TX_EN);
        set_register(UART_MR, MR_LOCAL_LOOPBACK);
        let dma = dma();
        let channel = dma.request_channel(None).unwrap();
        prepare(204);
        const SIZE: usize = 16;
        let out = [Block::new(source_address(0), UART_FIFO, SIZE).adjust(Adjust::Increment, Adjust::Fixed)];
        reset_heard();
        // SAFETY: this test's own memory, and that register.
        unsafe { dma.configure(channel, &Config::new(Direction::MemoryToPeripheral, &out).slot(0).callback(listen, ARG)).unwrap() };
        dma.start(channel).unwrap();
        wait_for_complete();
        assert_eq!(register(UART_SR) & SR_RX_EMPTY, 0, "it's in the FIFO");
        let back = [Block::new(UART_FIFO, dest_address(0), SIZE).adjust(Adjust::Fixed, Adjust::Increment)];
        reset_heard();
        // SAFETY: as above.
        unsafe { dma.configure(channel, &Config::new(Direction::PeripheralToMemory, &back).slot(1).callback(listen, ARG)).unwrap() };
        dma.start(channel).unwrap();
        wait_for_complete();
        wait_until("idle", || !dma.status(channel).unwrap().busy);
        dest_for_cpu();
        assert_copied(204, 0, 0, SIZE);
        assert_ne!(register(UART_SR) & SR_RX_EMPTY, 0, "all of it's come out");
        dma.release_channel(channel).unwrap();
    }
}

hermes::ktest_main!("dma_pl330");
