//! Tracing with no threads: there's only interrupts, and what the application adds itself.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicBool, Ordering::SeqCst};
use hermes::irq;
use hermes::sync::Semaphore;
use hermes::time::{self, Timeout, millis_to_ticks};
use hermes::tracing::{self, Event};

static DONE: Semaphore = Semaphore::new(0, 1);
static RAN: AtomicBool = AtomicBool::new(false);

hermes::ktest! {
    fn an_interrupt_is_recorded() {
        fn handler() {
            tracing::event(1, 2);
            RAN.store(true, SeqCst);
            DONE.give();
        }
        irq::connect(irq::SOFT_LINE, 1, handler).unwrap();
        tracing::clear();
        irq::raise_soft();
        DONE.take(Timeout::Ticks(millis_to_ticks(10_000))).unwrap();
        irq::disconnect(irq::SOFT_LINE);
        // The handler's marker comes between them, though the exit might not have gone in until now.
        let _ = time::now();
        let mut seen = 0;
        while let Some(record) = tracing::next() {
            match (seen, record.event) {
                (0, Event::IrqEnter { line }) if line == irq::SOFT_LINE => seen = 1,
                (1, Event::User { id: 1, value: 2 }) => seen = 2,
                (2, Event::IrqExit { line }) if line == irq::SOFT_LINE => seen = 3,
                _ => {}
            }
        }
        assert_eq!(seen, 3);
        assert!(RAN.load(SeqCst));
    }
}

hermes::ktest_main!("tracing_single");
