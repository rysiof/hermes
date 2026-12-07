//! `SYS_HEAP_HARDENING_FULL`: a write one byte past what a heap allows an allocation is found when it's
//! freed, and the kernel stops there. Run as a test of the harness: it passes only if this case fails,
//! saying why. The kernel heap first, as Rust's `Box` and the rest use it, then a heap of its own.
#![no_std]
#![no_main]

use hermes::mem;
use hermes::time::Timeout;

hermes::k_heap_define!(HEAP, 1024);

hermes::ktest! {
    fn everything_an_allocation_may_use_is_fine() {
        let memory = HEAP.alloc(40, Timeout::NoWait).unwrap();
        let usable = HEAP.usable_size(memory).unwrap();
        // SAFETY: all of it is this allocation's.
        unsafe { memory.as_ptr().write_bytes(0xa5, usable) };
        HEAP.check().unwrap();
        // SAFETY: from this heap, and finished with.
        unsafe { HEAP.free(memory) };
        let memory = mem::alloc(40, 16).unwrap();
        // SAFETY: as above, for the kernel heap.
        unsafe {
            memory.as_ptr().write_bytes(0xa5, 40);
            mem::free(memory);
        }
        mem::check().unwrap();
    }

    fn a_write_past_the_end_is_found_when_freed() {
        let memory = HEAP.alloc(40, Timeout::NoWait).unwrap();
        let usable = HEAP.usable_size(memory).unwrap();
        // SAFETY: deliberately one byte too many, changed whatever it was, into the heap's own canary, which
        // is still the heap's memory.
        unsafe {
            memory.as_ptr().write_bytes(0xa5, usable);
            let past = memory.as_ptr().add(usable);
            past.write(!past.read());
        }
        // SAFETY: from this heap.
        unsafe { HEAP.free(memory) };
    }
}

hermes::ktest_main!("heap_canary");
