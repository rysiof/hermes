//! A page fault in an interrupt handler can't wait for anything either.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicPtr, Ordering::SeqCst};
use hermes::irq;
use hermes::mm::paging::{self, RamStore};
use hermes::mm::{self, MapFlags};

extern crate alloc;

static MEMORY: AtomicPtr<u8> = AtomicPtr::new(core::ptr::null_mut());

fn handler() {
    // SAFETY: it's mapped: it just can't be got in, which is the point.
    let _ = unsafe { MEMORY.load(SeqCst).read_volatile() };
}

hermes::ktest! {
    fn breaks_the_rule() {
        paging::set_store(RamStore::new(alloc::vec![0; 8 * 4096]));
        MEMORY.store(mm::map_anon(4096, MapFlags::RW).unwrap(), SeqCst);
        irq::set_test_hook(Some(handler));
        irq::raise_soft();
        hermes::thread::sleep(1000);
        hermes::println!("still here, so nothing stopped it");
    }
}

hermes::ktest_main!("refuse");
