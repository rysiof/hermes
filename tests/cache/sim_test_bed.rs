//! `hermes::cache` from one end to the other, on a cache with contents: a model's, in the simulator's
//! port, as nothing else can show them. What goes wrong without each part is in kcore's own tests:
//! these are about what the kernel and the port make of that, and the port's own steps.
#![no_std]
#![no_main]

use hermes::cache::{self, DmaDirection, SharedCacheLine};
use hermes_arch::cache::test_bed::{self, Counts};

const LINE: usize = 64;
const SIZE: usize = 64 * LINE;

#[repr(align(64))]
struct Memory(#[allow(dead_code)] [u8; SIZE]);
static mut MEMORY: Memory = Memory([0; SIZE]);

/// Attached for one case, with nothing in memory or in the cache.
fn memory() -> usize {
    let base: *mut u8 = (&raw mut MEMORY).cast();
    // SAFETY: the test's own, and one case runs at a time.
    unsafe { base.write_bytes(0, SIZE) };
    test_bed::attach(base, SIZE);
    base as usize
}

fn cpu_fill(start: usize, size: usize, byte: u8) {
    for at in start..start + size {
        test_bed::cpu_write(at, byte);
    }
}

fn cpu_is(start: usize, size: usize, byte: u8) -> bool {
    (start..start + size).all(|at| test_bed::cpu_read(at) == byte)
}

fn device_fill(start: usize, size: usize, byte: u8) {
    for at in start..start + size {
        test_bed::device_write(at, byte);
    }
}

fn device_is(start: usize, size: usize, byte: u8) -> bool {
    (start..start + size).all(|at| test_bed::device_read(at) == byte)
}

fn p(address: usize) -> *mut u8 {
    address as *mut u8
}

fn invalidate(address: usize, size: usize) {
    // SAFETY: the model's, so it's only ever the test's own data.
    unsafe { cache::data_invalidate_range(p(address), size) };
}

fn sync_for_cpu(address: usize, size: usize, direction: DmaDirection) -> Result<(), SharedCacheLine> {
    // SAFETY: as above.
    unsafe { cache::dma_sync_for_cpu(p(address), size, direction) }
}

hermes::ktest! {
    fn data_on_its_own_stays_in_the_cache() {
        let base = memory();
        cpu_fill(base, LINE, 0xaa);
        assert!(device_is(base, LINE, 0));
        assert!(cpu_is(base, LINE, 0xaa));
        test_bed::detach();
    }

    fn flush_range_reaches_memory_and_keeps_the_line() {
        let base = memory();
        cpu_fill(base, LINE, 0xaa);
        cache::data_flush_range(p(base), LINE);
        assert!(device_is(base, LINE, 0xaa));
        assert!(test_bed::holds(base));
        assert!(!test_bed::is_dirty(base));
        test_bed::detach();
    }

    fn flush_and_invalidate_range_reaches_memory_and_drops_the_line() {
        let base = memory();
        cpu_fill(base, LINE, 0xaa);
        cache::data_flush_and_invalidate_range(p(base), LINE);
        assert!(device_is(base, LINE, 0xaa));
        assert!(!test_bed::holds(base));
        test_bed::detach();
    }

    fn invalidate_range_drops_the_range_and_nothing_else() {
        let base = memory();
        // Unaligned at both ends, with dirty neighbours in the same lines.
        let start = base + 8;
        let size = 2 * LINE;
        cpu_fill(base, 8, 0x11);
        cpu_fill(start, size, 0x55);
        cpu_fill(start + size, 8, 0x22);
        invalidate(start, size);
        assert_eq!(
            test_bed::counts(),
            Counts { clean_invalidate: 2, invalidate: 1, data_finish: 1, ..Default::default() },
        );
        assert!(cpu_is(base, 8, 0x11));
        assert!(cpu_is(start + size, 8, 0x22));
        // The whole line in the middle is what a dirty write was lost from: it was invalidated, for real.
        assert!(cpu_is(base + LINE, LINE, 0));
        test_bed::detach();
    }

    fn empty_ranges_do_nothing() {
        let base = memory();
        cpu_fill(base, LINE, 0xaa);
        cache::data_flush_range(p(base), 0);
        invalidate(base, 0);
        cache::data_flush_and_invalidate_range(p(base), 0);
        assert_eq!(test_bed::counts(), Counts::default());
        assert!(test_bed::is_dirty(base));
        test_bed::detach();
    }

    fn a_device_reads_a_buffer_flushed_for_it() {
        let base = memory();
        cpu_fill(base, 2 * LINE, 0xaa);
        cache::dma_sync_for_device(p(base), 2 * LINE, DmaDirection::ToDevice).unwrap();
        assert!(device_is(base, 2 * LINE, 0xaa));
        // And the CPU has nothing more to do, nor is anything done: it's not the device that wrote.
        let done = test_bed::counts();
        sync_for_cpu(base, 2 * LINE, DmaDirection::ToDevice).unwrap();
        assert_eq!(test_bed::counts(), done);
        test_bed::detach();
    }

    fn a_cpu_reads_what_a_device_wrote_through_speculation_and_evictions() {
        let base = memory();
        // Old data in the cache, dirty, and stale once the device has written.
        cpu_fill(base, 2 * LINE, 0xaa);
        cache::dma_sync_for_device(p(base), 2 * LINE, DmaDirection::FromDevice).unwrap();
        // Nothing dirty can land on what the device writes.
        assert!(!test_bed::holds(base));
        assert!(!test_bed::holds(base + LINE));
        // In the middle of it, the CPU loads a line, as it's allowed to, with what's there so far.
        test_bed::speculate(base + LINE);
        device_fill(base, 2 * LINE, 0xbb);
        test_bed::evict_all();
        test_bed::speculate(base);
        device_fill(base, 2 * LINE, 0xcc);
        sync_for_cpu(base, 2 * LINE, DmaDirection::FromDevice).unwrap();
        assert!(cpu_is(base, 2 * LINE, 0xcc));
        test_bed::detach();
    }

    fn what_goes_wrong_without_the_second_invalidate() {
        let base = memory();
        cache::dma_sync_for_device(p(base), LINE, DmaDirection::FromDevice).unwrap();
        test_bed::speculate(base);
        device_fill(base, LINE, 0xbb);
        // No `dma_sync_for_cpu`: what the speculation brought in is what's read.
        assert!(cpu_is(base, LINE, 0));
        test_bed::detach();
    }

    fn bidirectional_needs_both() {
        let base = memory();
        cpu_fill(base, LINE, 0xaa);
        cache::dma_sync_for_device(p(base), LINE, DmaDirection::Bidirectional).unwrap();
        assert!(device_is(base, LINE, 0xaa));
        test_bed::speculate(base);
        device_fill(base, LINE, 0xbb);
        sync_for_cpu(base, LINE, DmaDirection::Bidirectional).unwrap();
        assert!(cpu_is(base, LINE, 0xbb));
        test_bed::detach();
    }

    fn a_shared_line_is_refused_and_left_alone() {
        let base = memory();
        cpu_fill(base, 8, 0x11);
        assert_eq!(cache::dma_sync_for_device(p(base + 8), LINE, DmaDirection::FromDevice), Err(SharedCacheLine));
        assert_eq!(sync_for_cpu(base + 8, LINE, DmaDirection::FromDevice), Err(SharedCacheLine));
        assert_eq!(test_bed::counts(), Counts::default());
        assert!(test_bed::is_dirty(base));
        test_bed::detach();
    }

    fn what_a_device_can_read_can_share_lines() {
        let base = memory();
        cpu_fill(base, 2 * LINE, 0xaa);
        cache::dma_sync_for_device(p(base + 8), LINE, DmaDirection::ToDevice).unwrap();
        assert!(device_is(base + 8, LINE, 0xaa));
        test_bed::detach();
    }

    fn flush_all_reaches_memory_by_every_set_and_way() {
        let base = memory();
        // The model's whole size, so every way of every set.
        cpu_fill(base, 32 * LINE, 0xaa);
        cache::data_flush_all();
        assert!(device_is(base, 32 * LINE, 0xaa));
        assert!(test_bed::holds(base));
        assert!(!test_bed::is_dirty(base));
        assert_eq!(test_bed::counts().set_way, 32);
        assert_eq!(test_bed::counts().data_finish, 1);
        test_bed::detach();
    }

    fn flush_and_invalidate_all_empties_it() {
        let base = memory();
        cpu_fill(base, 32 * LINE, 0xaa);
        cache::data_flush_and_invalidate_all();
        assert!(device_is(base, 32 * LINE, 0xaa));
        assert!(!test_bed::holds(base));
        test_bed::detach();
    }

    fn invalidate_all_when_on_writes_back_so_as_to_lose_nothing() {
        let base = memory();
        cpu_fill(base, 32 * LINE, 0xaa);
        cache::data_invalidate_all();
        assert!(device_is(base, 32 * LINE, 0xaa));
        assert!(!test_bed::holds(base));
        test_bed::detach();
    }

    fn invalidate_all_when_off_really_does() {
        let base = memory();
        cache::data_disable();
        test_bed::garbage(&[base], 0xee);
        cache::data_invalidate_all();
        assert!(device_is(base, LINE, 0));
        assert!(!test_bed::holds(base));
        cache::data_enable();
        test_bed::detach();
    }

    fn disabling_writes_back_what_was_dirty() {
        let base = memory();
        cpu_fill(base, 4 * LINE, 0xaa);
        cache::data_disable();
        assert_eq!(cache::data_is_enabled(), Some(false));
        assert!(device_is(base, 4 * LINE, 0xaa));
        assert!(cpu_is(base, 4 * LINE, 0xaa));
        // Straight to memory, now.
        test_bed::cpu_write(base, 0x77);
        assert_eq!(test_bed::device_read(base), 0x77);
        cache::data_enable();
        test_bed::detach();
    }

    fn enabling_gets_rid_of_what_reset_left() {
        let base = memory();
        cache::data_disable();
        test_bed::cpu_write(base, 0x33);
        test_bed::garbage(&[base], 0xee);
        cache::data_enable();
        assert_eq!(cache::data_is_enabled(), Some(true));
        assert_eq!(test_bed::cpu_read(base), 0x33);
        test_bed::detach();
    }

    fn enabling_when_on_loses_nothing() {
        let base = memory();
        cpu_fill(base, LINE, 0xaa);
        cache::data_enable();
        assert!(test_bed::is_dirty(base));
        assert!(cpu_is(base, LINE, 0xaa));
        test_bed::detach();
    }

    fn instruction_maintenance_goes_by_line_or_all_of_it() {
        let base = memory();
        cache::instr_invalidate_range(p(base + 1), 2 * LINE);
        assert_eq!(test_bed::counts(), Counts { instr_line: 3, instr_finish: 1, ..Default::default() });
        cache::instr_invalidate_all();
        assert_eq!(test_bed::counts().instr_all, 1);
        assert_eq!(test_bed::counts().instr_finish, 2);
        cache::instr_disable();
        assert_eq!(cache::instr_is_enabled(), Some(false));
        cache::instr_enable();
        assert_eq!(cache::instr_is_enabled(), Some(true));
        assert_eq!(test_bed::counts().instr_all, 2);
        test_bed::detach();
    }
}

hermes::ktest_main!("cache_sim_test_bed");
