//! What thread switches and interrupts leave in the ring, for real ones. The workers are above main's
//! priority, so a switch is due the moment one starts.
#![no_std]
#![no_main]

#[macro_use]
mod common;

use common::in_interrupt;
use hermes::irq;
use hermes::sync::Semaphore;
use hermes::thread::{current, sleep};
use hermes::time::{Timeout, millis_to_ticks};
use hermes::tracing::{self, Event};

workers!(P5 5);

const LONG: Timeout = Timeout::Ticks(millis_to_ticks(10_000));

/// Whatever else the kernel does in the meantime, like a timer interrupt, goes past. This looks for
/// what matters in the records there are, in order.
fn find(mut wanted: impl FnMut(Event) -> bool) {
    while let Some(record) = tracing::next() {
        if wanted(record.event) {
            return;
        }
    }
    panic!("not in the trace");
}

static GO: Semaphore = Semaphore::new(0, 1);
static BACK: Semaphore = Semaphore::new(0, 1);

hermes::ktest! {
    fn a_thread_switch_says_who_from_and_who_to() {
        tracing::clear();
        let me = current().0;
        // It starts, blocks, is given a go, and ends.
        P5.run(|| {
            GO.take(LONG).unwrap();
            BACK.give();
        });
        tracing::event(1, 0);
        GO.give();
        BACK.take(LONG).unwrap();
        P5.join();

        let mut worker = None;
        // To the worker, as soon as it started, and back from it as it blocked.
        find(|event| match event {
            Event::ThreadSwitch { from, to } if from == Some(me) => {
                worker = Some(to);
                true
            }
            _ => false,
        });
        let worker = worker.unwrap();
        assert_ne!(worker, me);
        find(|event| event == Event::ThreadSwitch { from: Some(worker), to: me });
        find(|event| matches!(event, Event::User { id: 1, value: 0 }));
        // The same again, for the go.
        find(|event| event == Event::ThreadSwitch { from: Some(me), to: worker });
    }
}

hermes::ktest! {
    fn an_interrupt_goes_between_its_enter_and_exit() {
        tracing::clear();
        in_interrupt(|| tracing::event(2, 3));
        // Anything else that happened on other lines is passed over, but this order isn't.
        find(|event| event == Event::IrqEnter { line: irq::SOFT_LINE });
        find(|event| matches!(event, Event::User { id: 2, value: 3 }));
        find(|event| event == Event::IrqExit { line: irq::SOFT_LINE });
    }
}

hermes::ktest! {
    fn the_newest_push_out_the_oldest_and_it_says_how_many() {
        tracing::clear();
        assert_eq!(tracing::lost(), 0);
        // In numbers more than all the ring holds, with no sleeping and so no timer to speak of.
        for value in 0..40 {
            tracing::event(9, value);
        }
        assert!(tracing::lost() >= 8, "{}", tracing::lost());
        let mut last = None;
        while let Some(record) = tracing::next() {
            if let Event::User { id: 9, value } = record.event {
                // Not always the next, as an interrupt meanwhile can push out the next to be read.
                if let Some(last) = last {
                    assert!(value > last);
                }
                last = Some(value);
            }
        }
        assert_eq!(last, Some(39));
        assert!(tracing::next().is_none());
    }
}

hermes::ktest! {
    fn times_go_forward_and_records_can_go_out_as_bytes() {
        tracing::clear();
        tracing::event(4, 1);
        // Enough for a slow counter.
        sleep(3);
        tracing::event(4, 2);
        let mut first = None;
        let mut second = None;
        while let Some(record) = tracing::next() {
            let bytes = record.to_bytes();
            assert_eq!(tracing::Record::from_bytes(&bytes), Some(record));
            match record.event {
                Event::User { id: 4, value: 1 } => first = Some(record.time),
                Event::User { id: 4, value: 2 } => second = Some(record.time),
                _ => {}
            }
        }
        assert!(second.unwrap().wrapping_sub(first.unwrap()) > 0);
    }
}

hermes::ktest_main!("tracing");
