//! QEMU's `edu` device, with `-device edu`, which is a teaching model and not a real part. It's still
//! a bus master going through PCI's bus mastering with a real MSI. It has a buffer inside itself, and that's all it
//! can move data to or from, 4 KiB at a time, with a wait of 100 ms by the virtual clock each way.
#![no_std]
#![no_main]
#![allow(dead_code)]

include!("common.rs");

use hermes::dma::{Adjust, Direction, PeripheralPort};
use hermes_kcore::dma::edu::{BUFFER_SIZE, BUFFER_START};

fn dma() -> DmaRef {
    controller("dma_edu")
}

/// Into its buffer, and out again to somewhere else, which is how anything's seen to have got there.
fn round_trip(channel: u32, seed: u32, offset: u64, size: usize, source_at: usize, dest_at: usize) {
    let dma = dma();
    prepare(seed);
    let into = [Block::new(source_address(source_at), BUFFER_START + offset, size)];
    raw_copy(dma, channel, Config::new(Direction::MemoryToPeripheral, &into));
    let out = [Block::new(BUFFER_START + offset, dest_address(dest_at), size)];
    raw_copy(dma, channel, Config::new(Direction::PeripheralToMemory, &out));
    assert_copied(seed, source_at, dest_at, size);
}

hermes::ktest! {
    fn it_is_there_and_is_what_it_says() {
        let capabilities = dma().capabilities();
        assert_eq!(capabilities.channels, 1);
        assert_eq!(capabilities.max_block_size, BUFFER_SIZE as u64);
    }

    fn round_trips_of_some_sizes_with_an_interrupt_for_each() {
        let channel = dma().request_channel(None).unwrap();
        for (seed, offset, size, source_at, dest_at) in [
            (500, 0, 1, 0, 0),
            (501, 0, 16, 3, 5),
            (502, 100, 255, 0, 1),
            (503, 0, BUFFER_SIZE, 0, 0),
            (504, BUFFER_SIZE as u64 - 8, 8, 16, 32),
        ] {
            round_trip(channel, seed, offset, size, source_at, dest_at);
        }
        dma().release_channel(channel).unwrap();
    }

    fn its_interrupt_is_acknowledged() {
        let channel = dma().request_channel(None).unwrap();
        round_trip(channel, 507, 0, 16, 0, 0);
        dma().release_channel(channel).unwrap();
        const STATUS: usize = hermes_dt::labels::dma_edu::BAR_ADDRESS as usize + 0x24;
        // SAFETY: its interrupt status, with no effect from reading it.
        assert_eq!(unsafe { (STATUS as *const u32).read_volatile() }, 0);
    }

    fn it_only_does_what_it_can() {
        let dma = dma();
        let channel = dma.request_channel(None).unwrap();
        assert_eq!(dma.request_channel(None), Err(DmaError::NoChannel), "it only has the one");
        let block = [Block::new(source_address(0), dest_address(0), 16)];
        // SAFETY: refused, each of these.
        unsafe {
            let refused = dma.configure(channel, &Config::memory_to_memory(&block));
            assert_eq!(refused, Err(DmaError::Invalid(Invalid::Direction)));
            let big = [Block::new(source_address(0), BUFFER_START, BUFFER_SIZE + 1)];
            let refused = dma.configure(channel, &Config::new(Direction::MemoryToPeripheral, &big));
            assert_eq!(refused, Err(DmaError::Invalid(Invalid::BlockTooLarge)));
            let far = [Block::new(1 << 28, BUFFER_START, 16)];
            let refused = dma.configure(channel, &Config::new(Direction::MemoryToPeripheral, &far));
            assert_eq!(refused, Err(DmaError::Invalid(Invalid::AddressRange)));
        }
        dma.release_channel(channel).unwrap();
    }

    fn a_side_outside_its_buffer_is_refused_when_it_starts() {
        let dma = dma();
        let channel = dma.request_channel(None).unwrap();
        prepare(505);
        let outside = [Block::new(source_address(0), BUFFER_START + BUFFER_SIZE as u64, 16)];
        // SAFETY: refused when it starts.
        unsafe { dma.configure(channel, &Config::new(Direction::MemoryToPeripheral, &outside)).unwrap() };
        assert_eq!(dma.start(channel), Err(DmaError::Invalid(Invalid::AddressRange)));
        assert_eq!(dma.status(channel).unwrap().state, State::Failed(DmaError::Invalid(Invalid::AddressRange)));
        dma.release_channel(channel).unwrap();
    }

    // It's not possible to stop it. So stopping it doesn't make it not busy until it's done what it was told,
    // and that's what holds a buffer back from anybody until then.
    fn cancelling_waits_for_it_as_it_can_not_be_stopped() {
        static mut SOURCE: DmaAligned<[u8; 64]> = DmaAligned::new([0x3c; 64]);
        static mut DEST: DmaAligned<[u8; 64]> = DmaAligned::new([0; 64]);
        let channel = Channel::request(dma()).unwrap();
        // SAFETY: only this test takes these, and it's only run the once.
        let (source, dest) = unsafe { (&*(&raw const SOURCE), &mut *(&raw mut DEST)) };
        // SAFETY: this device's buffer, of which the device will only use this.
        let port = unsafe { PeripheralPort::new(BUFFER_START, 64, Adjust::Increment) };
        let into = channel.to_peripheral(source, port, Options::new()).ok().unwrap();
        assert!(!into.is_done(), "it's not going to be, for 100 ms");
        let started = hermes::time::uptime_millis();
        let finished = into.cancel();
        assert_eq!(finished.result, Err(DmaError::Stopped));
        assert!(hermes::time::uptime_millis() - started >= 50, "it had to wait for the device");
        // It's done it, though, so it's there to be had back, which is what cancelling didn't stop.
        let channel = finished.channel;
        let port = finished.dest;
        let finished = channel.from_peripheral(port, dest, Options::new()).ok().unwrap().wait();
        finished.result.unwrap();
        assert_eq!(finished.dest.value, [0x3c; 64]);
    }

    // What it's for: that's it's reached the memory, by bus mastering, which turned off means reading nothing.
    fn bus_mastering_is_on_as_it_has_to_be() {
        let channel = dma().request_channel(None).unwrap();
        round_trip(channel, 506, 0, 32, 0, 0);
        dma().release_channel(channel).unwrap();
    }
}

hermes::ktest_main!("dma_edu");
