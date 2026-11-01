//! What no test on QEMU can show, as it has no cache to get anything wrong with: a buffer owned by a
//! transfer, on a cache with contents. It's the model of a write-back cache in the simulator's port,
//! and a software controller on the far side of it, in memory, as a real device is. So a sync that's left
//! out, or that's in the wrong place, shows here as wrong data. It's what tells that all of `hermes::dma` is right.
//!
//! The CPU's side of this is `test_bed`'s, as the kernel can't run on the model.
#![no_std]
#![no_main]

use hermes::cache::DmaAligned;
use hermes::dma::{Channel, DmaError, Finished, Options};
use hermes_arch::cache::test_bed;
use hermes_drivers::dma::emul::emul0::CONTROLLER as ENGINE;

const LINE: usize = 64;
const SIZE: usize = 16 * LINE;
const BUFFER: usize = 4 * LINE;

static mut MEMORY: DmaAligned<[u8; SIZE]> = DmaAligned::new([0; SIZE]);

/// A source and a destination, in memory that's attached to the cache, empty, and not sharing a line.
fn memory() -> (&'static mut [u8], &'static mut [u8]) {
    let base: *mut u8 = (&raw mut MEMORY).cast();
    // SAFETY: the test's own, and one case runs at a time.
    unsafe { base.write_bytes(0, SIZE) };
    test_bed::attach(base, SIZE);
    // SAFETY: as above, and they're apart.
    unsafe {
        (
            core::slice::from_raw_parts_mut(base, BUFFER),
            core::slice::from_raw_parts_mut(base.add(8 * LINE), BUFFER),
        )
    }
}

fn address(slice: &[u8]) -> usize {
    slice.as_ptr() as usize
}

fn cpu_fill(start: usize, size: usize, byte: u8) {
    for at in start..start + size {
        test_bed::cpu_write(at, byte);
    }
}

fn cpu_is(start: usize, size: usize, byte: u8) -> bool {
    (start..start + size).all(|at| test_bed::cpu_read(at) == byte)
}

fn device_is(start: usize, size: usize, byte: u8) -> bool {
    (start..start + size).all(|at| test_bed::device_read(at) == byte)
}

fn channel() -> Channel {
    Channel::request(hermes::dma::get("emul0").unwrap()).unwrap()
}

fn wait_until(what: &str, condition: impl Fn() -> bool) {
    let deadline = hermes::time::uptime_millis() + 20_000;
    while !condition() {
        assert!(hermes::time::uptime_millis() < deadline, "never happened: {what}");
        hermes::time::sleep(1);
    }
}

fn run(source: &'static mut [u8], dest: &'static mut [u8]) -> (&'static mut [u8], &'static mut [u8]) {
    let Finished {
        source, dest, result, ..
    } = channel().transfer(source, dest, Options::new()).ok().unwrap().wait();
    result.unwrap();
    (source, dest)
}

hermes::ktest! {
    fn a_device_reads_what_the_cpu_has_only_put_in_its_cache() {
        let (source, dest) = memory();
        let (from, to) = (address(source), address(dest));
        cpu_fill(from, BUFFER, 0xaa);
        assert!(device_is(from, BUFFER, 0), "it's only in the cache, as far as anything else can see");
        let _ = run(source, dest);
        assert!(device_is(to, BUFFER, 0xaa));
        test_bed::detach();
    }

    fn the_cpu_sees_what_a_device_wrote_after_having_had_the_old_contents() {
        let (source, dest) = memory();
        let (from, to) = (address(source), address(dest));
        cpu_fill(from, BUFFER, 0xbb);
        assert!(cpu_is(to, BUFFER, 0), "in the cache now, and clean");
        let _ = run(source, dest);
        assert!(cpu_is(to, BUFFER, 0xbb));
        test_bed::detach();
    }

    fn the_cpu_loading_a_line_during_the_transfer_does_not_matter() {
        let (source, dest) = memory();
        let (from, to) = (address(source), address(dest));
        cpu_fill(from, BUFFER, 0xcc);
        let channel = channel();
        let number = channel.number();
        ENGINE.hardware().hold_after(number, 64);
        let transfer = channel.transfer(source, dest, Options::new()).ok().unwrap();
        wait_until("it getting that far", || ENGINE.hardware().moved(number) == 64);
        // A CPU loads what it likes, when it likes, whatever a program has said. This is the old contents of the rest.
        for line in 0..4 {
            test_bed::speculate(to + line * LINE);
        }
        ENGINE.hardware().let_go(number);
        transfer.wait().result.unwrap();
        assert!(cpu_is(to, BUFFER, 0xcc), "those lines were forgotten");
        test_bed::detach();
    }

    fn what_the_cpu_left_dirty_cannot_land_on_top_of_what_a_device_wrote() {
        let (source, dest) = memory();
        let (from, to) = (address(source), address(dest));
        cpu_fill(from, BUFFER, 0xdd);
        cpu_fill(to, BUFFER, 0x11);
        let channel = channel();
        let number = channel.number();
        ENGINE.hardware().hold_after(number, 64);
        let transfer = channel.transfer(source, dest, Options::new()).ok().unwrap();
        wait_until("it getting that far", || ENGINE.hardware().moved(number) == 64);
        // If anything of it was still in the cache, dirty, here's where that's written over what the device did.
        test_bed::evict_all();
        assert!(device_is(to, 64, 0xdd));
        ENGINE.hardware().let_go(number);
        transfer.wait().result.unwrap();
        test_bed::evict_all();
        assert!(device_is(to, BUFFER, 0xdd));
        assert!(cpu_is(to, BUFFER, 0xdd));
        test_bed::detach();
    }

    fn a_cancelled_transfer_comes_back_right_as_far_as_it_got() {
        let (source, dest) = memory();
        let (from, to) = (address(source), address(dest));
        cpu_fill(from, BUFFER, 0xee);
        let channel = channel();
        let number = channel.number();
        ENGINE.hardware().hold_after(number, 2 * LINE as u64);
        let transfer = channel.transfer(source, dest, Options::new()).ok().unwrap();
        wait_until("it getting that far", || ENGINE.hardware().moved(number) == 2 * LINE as u64);
        test_bed::speculate(to);
        let finished = transfer.cancel();
        assert_eq!(finished.result, Err(DmaError::Stopped));
        assert!(cpu_is(to, 2 * LINE, 0xee));
        assert!(cpu_is(to + 2 * LINE, 2 * LINE, 0));
        test_bed::detach();
    }

    fn a_dropped_transfer_leaves_the_memory_as_the_cpu_can_trust_it() {
        let (source, dest) = memory();
        let (from, to) = (address(source), address(dest));
        cpu_fill(from, BUFFER, 0x77);
        let channel = channel();
        let number = channel.number();
        ENGINE.hardware().hold_after(number, 0);
        let transfer = channel.transfer(source, dest, Options::new()).ok().unwrap();
        // The old contents, loaded before the device has got to them.
        test_bed::speculate(to);
        ENGINE.hardware().hold_after(number, LINE as u64);
        wait_until("it getting that far", || ENGINE.hardware().moved(number) == LINE as u64);
        drop(transfer);
        assert!(cpu_is(to, LINE, 0x77));
        test_bed::detach();
    }

    fn a_destination_sharing_a_line_is_refused_with_its_neighbours_left_alone() {
        let (source, dest) = memory();
        let (from, to) = (address(source), address(dest));
        cpu_fill(from, BUFFER, 0xa1);
        // Its neighbours' dirty data, in the same lines as the buffer, in the cache and nowhere else.
        cpu_fill(to, 8, 0x22);
        cpu_fill(to + LINE + 8, 8, 0x33);
        let inside = &mut dest[8..LINE + 8];
        let refused = channel().transfer(source, inside, Options::new()).err().unwrap();
        assert_eq!(refused.error, DmaError::SharedCacheLine);
        // No maintenance at all, so nothing's happened to them or to the source, and nothing moved.
        assert!(test_bed::is_dirty(from));
        assert!(test_bed::is_dirty(to));
        assert!(cpu_is(to, 8, 0x22));
        assert!(cpu_is(to + LINE + 8, 8, 0x33));
        assert!(device_is(to + 8, LINE, 0));
        test_bed::detach();
    }

    fn a_source_sharing_a_line_is_fine_and_its_neighbours_stay_dirty_if_they_were() {
        let (source, dest) = memory();
        let (from, to) = (address(source), address(dest));
        cpu_fill(from, 2 * LINE, 0x44);
        let piece: &'static mut [u8] = &mut source[8..2 * LINE + 8];
        let target: &'static mut [u8] = &mut dest[..2 * LINE];
        channel().transfer(piece, target, Options::new()).ok().unwrap().wait().result.unwrap();
        assert!(device_is(to, 2 * LINE - 8, 0x44));
        test_bed::detach();
    }

    fn a_copy_that_is_borrowed_is_kept_in_step_too() {
        let (source, dest) = memory();
        let (from, to) = (address(source), address(dest));
        cpu_fill(from, BUFFER, 0x55);
        cpu_fill(to, BUFFER, 0x66);
        channel().copy(source, dest).unwrap();
        test_bed::evict_all();
        assert!(device_is(to, BUFFER, 0x55));
        assert!(cpu_is(to, BUFFER, 0x55));
        test_bed::detach();
    }

    fn a_scope_ending_with_the_handle_forgotten_is_kept_in_step_too() {
        let (source, dest) = memory();
        let (from, to) = (address(source), address(dest));
        cpu_fill(from, BUFFER, 0x88);
        let mut channel = channel();
        let number = channel.number();
        ENGINE.hardware().hold_after(number, 0);
        channel.scope(|scope| {
            let transfer = scope.start(source, dest).unwrap();
            // The old contents, loaded before the device has got to them.
            test_bed::speculate(to);
            ENGINE.hardware().hold_after(number, LINE as u64);
            wait_until("it getting that far", || ENGINE.hardware().moved(number) == LINE as u64);
            core::mem::forget(transfer);
        });
        assert!(cpu_is(to, LINE, 0x88));
        assert!(cpu_is(to + LINE, LINE, 0));
        test_bed::detach();
    }

    fn what_the_cpu_left_dirty_in_a_scope_cannot_land_on_top_of_what_a_device_wrote() {
        let (source, dest) = memory();
        let (from, to) = (address(source), address(dest));
        cpu_fill(from, BUFFER, 0xd1);
        cpu_fill(to, BUFFER, 0x12);
        let mut channel = channel();
        let number = channel.number();
        ENGINE.hardware().hold_after(number, LINE as u64);
        channel.scope(|scope| {
            let transfer = scope.start(source, dest).unwrap();
            wait_until("it getting that far", || ENGINE.hardware().moved(number) == LINE as u64);
            test_bed::evict_all();
            assert!(device_is(to, LINE, 0xd1));
            ENGINE.hardware().let_go(number);
            transfer.wait().unwrap();
        });
        assert!(cpu_is(to, BUFFER, 0xd1));
        test_bed::detach();
    }

    fn a_borrowed_destination_sharing_a_line_is_refused_too() {
        let (source, dest) = memory();
        let from = address(source);
        cpu_fill(from, LINE, 0x99);
        assert_eq!(channel().copy(&source[..LINE], &mut dest[1..LINE + 1]), Err(DmaError::SharedCacheLine));
        assert!(test_bed::is_dirty(from), "nothing's been done to anything");
        test_bed::detach();
    }
}

hermes::ktest_main!("dma_sim_coherency");
