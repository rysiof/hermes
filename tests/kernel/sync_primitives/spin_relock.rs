//! Locking a spinlock this CPU holds has to be caught, not spun on forever.
#![no_std]
#![no_main]

use hermes::sync::SpinLock;

static LOCK: SpinLock<u32> = SpinLock::new(0);

hermes::ktest! {
    fn locks_twice() {
        let _first = LOCK.lock();
        let _second = LOCK.lock();
    }
}

hermes::ktest_main!("spin_relock");
