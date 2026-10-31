//! Going to sleep with a spinlock held would take its masked interrupts to another thread.
#![no_std]
#![no_main]

use hermes::sync::SpinLock;

static LOCK: SpinLock<u32> = SpinLock::new(0);

hermes::ktest! {
    fn sleeps_holding_it() {
        let _guard = LOCK.lock();
        hermes::thread::sleep(1);
    }
}

hermes::ktest_main!("spin_block");
