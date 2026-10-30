//! Damaging the bottom of a stack must be caught by the sentinel at the next switch.
#![no_std]
#![no_main]

use hermes::thread::yield_now;

fn overruns_its_stack() {
    // Stacks are static and only 16-byte aligned, so find the bottom by stepping down
    // from a local to the nearest canary rather than assuming an address.
    let marker = 0u8;
    let mut cursor = core::hint::black_box(&raw const marker) as usize & !(align_of::<usize>() - 1);
    // SAFETY: not safe at all, deliberately. Walks this thread's own 1 KiB stack, and
    // stops at the canary that the kernel put at its bottom.
    unsafe {
        let canary = 0x5aa5_c33c_u32 as usize;
        while (cursor as *const usize).read_volatile() != canary {
            cursor -= size_of::<usize>();
        }
        (cursor as *mut usize).write_volatile(0);
    }
    yield_now();
}

hermes::thread!(OVERRUN, stack = 1024, priority = 16, overruns_its_stack);

hermes::ktest! {
    fn overflow_is_detected() {
        OVERRUN.start();
        OVERRUN.join();
    }
}

hermes::ktest_main!("meta");
