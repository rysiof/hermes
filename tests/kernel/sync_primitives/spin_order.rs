//! The first of two guards going first would unmask interrupts with the second still held.
#![no_std]
#![no_main]

use hermes::sync::SpinLock;

static FIRST: SpinLock<u32> = SpinLock::new(0);
static SECOND: SpinLock<u32> = SpinLock::new(0);

hermes::ktest! {
    fn drops_them_in_the_order_taken() {
        let first = FIRST.lock();
        let second = SECOND.lock();
        drop(first);
        drop(second);
    }
}

hermes::ktest_main!("spin_order");
