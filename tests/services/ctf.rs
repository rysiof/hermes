//! A trace in Zephyr's CTF, for the far end to read by Zephyr's metadata: `tools/ctf/ctf_peer.py`, which the
//! BUILD file tells what this did, in order. Over the UART chosen as `hermes,tracing-uart` as it happens, or
//! in RAM, which the test bench then dumps out of QEMU for the peer to read.
//!
//! The worker is above main's priority, so it runs as soon as it's started and as soon as it's given its
//! semaphore, which is what puts the switches where the peer looks for them.
#![no_std]
#![no_main]

#[macro_use]
mod common;

use common::in_interrupt;
use hermes::sync::{Mutex, Semaphore, WaitError};
use hermes::time::Timeout;
use hermes::tracing;

static GO: Semaphore = Semaphore::new(0, 1);
static LOCK: Mutex = Mutex::new();

fn traced() {
    GO.take(Timeout::Forever).unwrap();
    LOCK.lock(Timeout::Forever).unwrap();
    LOCK.unlock().unwrap();
}

hermes::thread!(TRACED, stack = 4096, priority = 5, traced);

hermes::ktest! {
    fn what_happened_goes_out_as_zephyrs_events() {
        #[cfg(CONFIG_TRACING_BACKEND_RAM)]
        tracing::ram_clear();
        tracing::named_event("start", 1, 2);
        // It runs at once, and blocks on GO.
        TRACED.start();
        assert_eq!(GO.take(Timeout::NoWait), Err(WaitError::WouldBlock));
        // It runs again from inside this, and ends.
        GO.give();
        TRACED.join();
        in_interrupt(|| tracing::named_event("in_isr", 3, 4));
        tracing::named_event("end", 5, 6);

        #[cfg(CONFIG_TRACING_BACKEND_RAM)]
        {
            let (address, length, full) = tracing::ram_trace();
            assert!(!full, "RAM_TRACING_BUFFER_SIZE is too small for this test");
            assert!(length > 0);
            hermes::test::bench(
                "monitor",
                format_args!("memsave {address:#x} {length} \"{{tmpdir}}/ram_tracing.bin\""),
            );
        }
    }
}

hermes::ktest_main!("ctf");
