//! The two ways a CPU can wait for another at a lock, as what `SpinLock` and the kernel lock are built
//! on when there are several CPUs. There's no interrupt masking here: that's the kernel's part.
//!
//! These need compare-and-swap, which the only CPU family here without it never needs SMP on.

use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

/// Whoever gets there first. The smallest, and no promises: a CPU can in principle lose every time.
pub struct TestAndSet(AtomicBool);

impl TestAndSet {
    pub const fn new() -> Self {
        Self(AtomicBool::new(false))
    }

    pub fn lock(&self) {
        self.lock_with(|| {});
    }

    /// As `lock`, calling `wait` each time round while it waits: for what a CPU has to answer even then.
    pub fn lock_with(&self, mut wait: impl FnMut()) {
        while self
            .0
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            // Only reading while it's held, which leaves the line to whoever's about to let go.
            while self.0.load(Ordering::Relaxed) {
                wait();
                core::hint::spin_loop();
            }
        }
    }

    pub fn try_lock(&self) -> bool {
        self.0
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_ok()
    }

    /// Only for whoever holds it.
    pub fn unlock(&self) {
        self.0.store(false, Ordering::Release);
    }

    pub fn is_locked(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

impl Default for TestAndSet {
    fn default() -> Self {
        Self::new()
    }
}

/// First come, first served, as at a deli counter: `TICKET_SPINLOCKS`. The wait is bounded by how many
/// other CPUs there are, whatever their relative speeds.
pub struct Ticket {
    next: AtomicU32,
    serving: AtomicU32,
}

impl Ticket {
    pub const fn new() -> Self {
        Self {
            next: AtomicU32::new(0),
            serving: AtomicU32::new(0),
        }
    }

    pub fn lock(&self) {
        self.lock_with(|| {});
    }

    /// As `lock`, calling `wait` each time round while it waits: for what a CPU has to answer even then.
    pub fn lock_with(&self, mut wait: impl FnMut()) {
        // Nothing needs ordering yet: all that's being taken here is a place in the queue.
        let ticket = self.next.fetch_add(1, Ordering::Relaxed);
        while self.serving.load(Ordering::Acquire) != ticket {
            wait();
            core::hint::spin_loop();
        }
    }

    /// Fails if anyone holds it or is queueing for it, so it can't jump the queue.
    pub fn try_lock(&self) -> bool {
        let serving = self.serving.load(Ordering::Relaxed);
        self.next
            .compare_exchange(serving, serving.wrapping_add(1), Ordering::Acquire, Ordering::Relaxed)
            .is_ok()
    }

    /// Only for whoever holds it.
    pub fn unlock(&self) {
        // Only the holder writes this, so reading it back needs no ordering.
        let serving = self.serving.load(Ordering::Relaxed);
        self.serving.store(serving.wrapping_add(1), Ordering::Release);
    }

    pub fn is_locked(&self) -> bool {
        self.next.load(Ordering::Relaxed) != self.serving.load(Ordering::Relaxed)
    }
}

impl Default for Ticket {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::sync::atomic::{AtomicU64, AtomicUsize};
    use std::sync::Arc;
    use std::vec::Vec;

    trait Lock: Send + Sync + 'static {
        fn new() -> Self;
        fn lock(&self);
        fn try_lock(&self) -> bool;
        fn unlock(&self);
        fn is_locked(&self) -> bool;
    }

    macro_rules! impl_lock {
        ($t:ty) => {
            impl Lock for $t {
                fn new() -> Self {
                    <$t>::new()
                }
                fn lock(&self) {
                    <$t>::lock(self)
                }
                fn try_lock(&self) -> bool {
                    <$t>::try_lock(self)
                }
                fn unlock(&self) {
                    <$t>::unlock(self)
                }
                fn is_locked(&self) -> bool {
                    <$t>::is_locked(self)
                }
            }
        };
    }
    impl_lock!(TestAndSet);
    impl_lock!(Ticket);

    /// Host threads really do run at once here, so a count kept by separate reads and writes comes out
    /// short unless the lock lets one thread in at a time. This crate has no unsafe code, not even to
    /// have a cell with no atomics at all in it.
    struct Shared<L> {
        lock: L,
        count: AtomicU64,
        inside: AtomicUsize,
    }

    fn stress<L: Lock>() {
        const THREADS: usize = 8;
        const ROUNDS: u64 = 40_000;
        let shared = Arc::new(Shared {
            lock: L::new(),
            count: AtomicU64::new(0),
            inside: AtomicUsize::new(0),
        });
        let handles: Vec<_> = (0..THREADS)
            .map(|_| {
                let shared = shared.clone();
                std::thread::spawn(move || {
                    for round in 0..ROUNDS {
                        if round % 16 == 0 {
                            while !shared.lock.try_lock() {
                                core::hint::spin_loop();
                            }
                        } else {
                            shared.lock.lock();
                        }
                        assert_eq!(shared.inside.fetch_add(1, Ordering::Relaxed), 0);
                        let count = shared.count.load(Ordering::Relaxed);
                        shared.count.store(count + 1, Ordering::Relaxed);
                        assert_eq!(shared.inside.fetch_sub(1, Ordering::Relaxed), 1);
                        shared.lock.unlock();
                    }
                })
            })
            .collect();
        for handle in handles {
            handle.join().unwrap();
        }
        assert_eq!(shared.count.load(Ordering::Relaxed), THREADS as u64 * ROUNDS);
        assert!(!shared.lock.is_locked());
    }

    fn basics<L: Lock>() {
        let lock = L::new();
        assert!(!lock.is_locked());
        assert!(lock.try_lock());
        assert!(lock.is_locked());
        assert!(!lock.try_lock());
        lock.unlock();
        assert!(!lock.is_locked());
        lock.lock();
        assert!(!lock.try_lock());
        lock.unlock();
        assert!(lock.try_lock());
        lock.unlock();
    }

    #[test]
    fn test_and_set_basics() {
        basics::<TestAndSet>();
    }

    #[test]
    fn ticket_basics() {
        basics::<Ticket>();
    }

    #[test]
    fn test_and_set_keeps_a_count_exact() {
        stress::<TestAndSet>();
    }

    #[test]
    fn ticket_keeps_a_count_exact() {
        stress::<Ticket>();
    }

    /// The tickets are what say who's next, and that survives the counters wrapping.
    #[test]
    fn tickets_are_served_in_order_across_the_wrap() {
        let lock = Ticket {
            next: AtomicU32::new(u32::MAX - 1),
            serving: AtomicU32::new(u32::MAX - 1),
        };
        for _ in 0..5 {
            lock.lock();
            assert!(!lock.try_lock());
            lock.unlock();
            assert!(lock.try_lock());
            lock.unlock();
        }
        assert!(!lock.is_locked());
    }

    /// A queue of waiters gets in in the order it queued, which a test-and-set lock doesn't promise.
    #[test]
    fn tickets_are_first_come_first_served() {
        const WAITERS: usize = 6;
        let lock = Arc::new(Ticket::new());
        let order = Arc::new(AtomicUsize::new(0));
        lock.lock();
        let mut handles = Vec::new();
        for waiter in 0..WAITERS {
            let (shared, order) = (lock.clone(), order.clone());
            handles.push(std::thread::spawn(move || {
                shared.lock();
                let place = order.fetch_add(1, Ordering::Relaxed);
                shared.unlock();
                assert_eq!(place, waiter);
            }));
            // Doesn't go on until that thread has its ticket.
            while lock.next.load(Ordering::Relaxed) != waiter as u32 + 2 {
                std::thread::yield_now();
            }
        }
        lock.unlock();
        for handle in handles {
            handle.join().unwrap();
        }
    }
}
