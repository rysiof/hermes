//! A Pentium's `f64` lives in the x87's registers, which a thread has to find as it left them.
#![no_std]
#![no_main]

use core::arch::asm;
use core::sync::atomic::{AtomicU32, Ordering::SeqCst};
use hermes::thread::yield_now;

extern "C" fn yield_once() {
    yield_now();
}

/// Leaves `value` on the x87's stack, calls yield, and takes back what's there, as a call in Rust never
/// would: anything that matters to it is in memory by then.
fn across_a_switch(value: f64) -> f64 {
    let mut slot = value;
    // SAFETY: balanced on the x87's stack, and the call follows the C ABI, which is declared.
    unsafe {
        asm!(
            "fld qword ptr [{slot}]",
            "call {yield_once}",
            "fstp qword ptr [{slot}]",
            slot = in(reg) &raw mut slot,
            yield_once = sym yield_once,
            out("eax") _, out("ecx") _, out("edx") _,
        );
    }
    slot
}

static SWITCHES: AtomicU32 = AtomicU32::new(0);

fn partner() {
    for i in 0..1000 {
        let value = 2.5 + i as f64;
        assert_eq!(across_a_switch(value), value);
        SWITCHES.fetch_add(1, SeqCst);
    }
}

hermes::thread!(PARTNER, stack = 4096, priority = 16, partner);

hermes::ktest! {
    fn x87_registers_survive_a_switch() {
        PARTNER.start();
        for i in 0..1000 {
            let value = 1000.5 - i as f64;
            assert_eq!(across_a_switch(value), value);
        }
        PARTNER.join();
        assert_eq!(SWITCHES.load(SeqCst), 1000);
    }

    // What floating point needs from everything else: it works at all, in a new thread.
    fn arithmetic_works() {
        let third = core::hint::black_box(1.0f64) / core::hint::black_box(3.0f64);
        assert!((third * 3.0 - 1.0).abs() < 1e-12);
    }
}

hermes::ktest_main!("x87");
