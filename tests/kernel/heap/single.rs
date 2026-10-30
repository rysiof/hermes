//! Dynamic memory doesn't depend on there being threads.
#![no_std]
#![no_main]

extern crate alloc;

use alloc::vec::Vec;
use hermes::mem;

hermes::ktest! {
    fn vectors_work_without_threads() {
        let before = mem::stats();
        {
            let mut numbers = Vec::new();
            numbers.resize(4096, 3u8);
            assert_eq!(numbers.iter().map(|n| *n as u32).sum::<u32>(), 12288);
        }
        assert_eq!(mem::stats().free_bytes, before.free_bytes);
        mem::check().unwrap();
    }
}

hermes::ktest_main!("heap_single");
