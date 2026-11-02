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
            // Which covers the x87's stack, or the compiler would leave something there too.
            clobber_abi("C"),
        );
    }
    slot
}

static SWITCHES: AtomicU32 = AtomicU32::new(0);
/// Which of the two ran last, as this shows nothing unless they really do take turns.
static LAST: AtomicU32 = AtomicU32::new(0);

fn turn(who: u32) {
    if LAST.swap(who, SeqCst) != who {
        SWITCHES.fetch_add(1, SeqCst);
    }
}

fn partner() {
    for i in 0..1000 {
        let value = 2.5 + i as f64;
        turn(1);
        assert_eq!(across_a_switch(value), value);
    }
}

hermes::thread!(
    PARTNER,
    stack = 4096,
    priority = hermes_config::MAIN_THREAD_PRIORITY as u8,
    partner
);

hermes::ktest! {
    fn x87_registers_survive_a_switch() {
        PARTNER.start();
        for i in 0..1000 {
            let value = 1000.5 - i as f64;
            turn(2);
            assert_eq!(across_a_switch(value), value);
        }
        PARTNER.join();
        assert!(SWITCHES.load(SeqCst) > 1000, "only took {} turns", SWITCHES.load(SeqCst));
    }

    // The C library's functions, which are this port's since it's nothing Rust's own target has.
    fn memory_functions_do_what_they_say() {
        let mut bytes = [0u8; 16];
        for (i, byte) in bytes.iter_mut().enumerate() {
            *byte = i as u8;
        }
        // By lengths the compiler can't see, or it wouldn't call anything.
        let eight = core::hint::black_box(8);
        let mut forward = core::hint::black_box(bytes);
        forward.copy_within(4..4 + eight, 2);
        assert_eq!(forward[2..10], [4, 5, 6, 7, 8, 9, 10, 11]);
        assert_eq!(forward[10..], bytes[10..]);
        let mut backward = core::hint::black_box(bytes);
        backward.copy_within(2..2 + eight, 4);
        assert_eq!(backward[4..12], [2, 3, 4, 5, 6, 7, 8, 9]);
        assert_eq!(backward[..4], bytes[..4]);
        let mut clear = core::hint::black_box(bytes);
        clear[3..1 + eight].fill(0x5a);
        assert_eq!(clear[2..10], [2, 0x5a, 0x5a, 0x5a, 0x5a, 0x5a, 0x5a, 9]);
        let less = core::hint::black_box([1u8, 2, 3, 4, 5, 6, 7, 8, 9]);
        let more = core::hint::black_box([1u8, 2, 3, 4, 5, 6, 7, 8, 10]);
        assert!(less < more);
        assert_ne!(less, more);
        assert_eq!(less, core::hint::black_box(less));
    }

    // What floating point needs from everything else: it works at all, in a new thread.
    fn arithmetic_works() {
        let third = core::hint::black_box(1.0f64) / core::hint::black_box(3.0f64);
        assert!((third * 3.0 - 1.0).abs() < 1e-12);
    }
}

hermes::ktest_main!("x87");
