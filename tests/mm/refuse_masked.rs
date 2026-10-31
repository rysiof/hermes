//! A page fault with interrupts masked can't wait for anything, so it ends the image with a panic that
//! says why, rather than hanging.
#![no_std]
#![no_main]

use hermes::lock::KernelGuard;
use hermes::mm::paging::{self, RamStore};
use hermes::mm::{self, MapFlags};

extern crate alloc;

hermes::ktest! {
    fn breaks_the_rule() {
        paging::set_store(RamStore::new(alloc::vec![0; 8 * 4096]));
        let memory = mm::map_anon(4096, MapFlags::RW).unwrap();
        let _guard = KernelGuard::lock();
        // SAFETY: it's mapped: it just can't be got in, which is the point.
        let _ = unsafe { memory.read_volatile() };
        hermes::println!("still here, so nothing stopped it");
    }
}

hermes::ktest_main!("refuse");
