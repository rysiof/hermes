//! On a board that says devices see into the caches, a transfer does nothing to them at all.
#![no_std]
#![no_main]

use hermes::cache::{self, DmaDirection};
use hermes_arch::cache::test_bed;

const SIZE: usize = 256;

#[repr(align(64))]
struct Memory(#[allow(dead_code)] [u8; SIZE]);
static mut MEMORY: Memory = Memory([0; SIZE]);

hermes::ktest! {
    fn nothing_is_done() {
        let base: *mut u8 = (&raw mut MEMORY).cast();
        test_bed::attach(base, SIZE);
        assert!(cache::dma_is_coherent());
        assert!(!cache::dma_needs_maintenance());
        assert!(cache::dma_range_is_exclusive(base.wrapping_add(1), 3));
        test_bed::cpu_write(base as usize, 1);
        cache::dma_sync_for_device(base, 64, DmaDirection::Bidirectional).unwrap();
        // SAFETY: the test's own.
        unsafe { cache::dma_sync_for_cpu(base, 64, DmaDirection::Bidirectional).unwrap() };
        assert_eq!(test_bed::counts(), Default::default());
        assert!(test_bed::is_dirty(base as usize));
        test_bed::detach();
    }
}

hermes::ktest_main!("cache_sim_coherent");
