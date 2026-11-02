//! What these tests share: threads to run things on, an interrupt on demand, and a way to note the
//! order things happened in. Workers above main's priority of 16 run the moment they're started and
//! until they block, so what has happened by the time main gets back is certain, however the host is
//! loaded.
#![allow(dead_code, unused_macros)]

use core::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering::SeqCst};
use hermes::irq;
use hermes::thread::{Thread, sleep};
use hermes::time::{millis_to_ticks, now};

/// A thread that runs whatever it's given. Declaring one per case would run out of threads, as a
/// thread's slot goes when it's restarted, but not when it's finished.
pub struct Worker {
    pub thread: &'static Thread,
    pub job: &'static AtomicUsize,
}

impl Worker {
    pub fn run(&self, job: fn()) {
        self.job.store(job as usize, SeqCst);
        self.thread.start();
    }

    pub fn join(&self) {
        self.thread.join();
    }

    pub fn is_finished(&self) -> bool {
        self.thread.is_finished()
    }
}

macro_rules! workers {
    ($($name:ident $priority:literal),+ $(,)?) => { $(
        #[allow(non_snake_case)]
        mod $name {
            use super::*;
            pub static JOB: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);
            fn entry() {
                // SAFETY: `Worker::run` put a `fn()` there.
                let job: fn() = unsafe { core::mem::transmute(JOB.load(core::sync::atomic::Ordering::SeqCst)) };
                job();
            }
            hermes::thread!(THREAD, stack = 8192, priority = $priority, entry);
            pub static WORKER: common::Worker = common::Worker { thread: &THREAD, job: &JOB };
        }
        use $name::WORKER as $name;
    )+ };
}

/// Waits for something that takes other threads, or time, to come true.
pub fn until(mut condition: impl FnMut() -> bool) {
    let deadline = now() + millis_to_ticks(10_000);
    while !condition() {
        assert!(now() < deadline, "timed out waiting");
        sleep(1);
    }
}

/// Runs a handler for one soft interrupt, and waits for it to have run.
pub fn in_interrupt(handler: fn()) {
    static RAN: AtomicBool = AtomicBool::new(false);
    static HANDLER: AtomicUsize = AtomicUsize::new(0);
    fn run() {
        assert!(irq::in_isr());
        // SAFETY: `in_interrupt` put a `fn()` there.
        let handler: fn() = unsafe { core::mem::transmute(HANDLER.load(SeqCst)) };
        handler();
        RAN.store(true, SeqCst);
    }
    RAN.store(false, SeqCst);
    HANDLER.store(handler as usize, SeqCst);
    irq::connect(irq::SOFT_LINE, 1, run).unwrap();
    irq::raise_soft();
    until(|| RAN.load(SeqCst));
    irq::disconnect(irq::SOFT_LINE);
}

/// Appends a digit to a number, to record what order things happened in.
static ORDER: AtomicU32 = AtomicU32::new(0);

pub fn order(digit: u32) {
    ORDER.store(ORDER.load(SeqCst) * 10 + digit, SeqCst);
}

pub fn take_order() -> u32 {
    ORDER.swap(0, SeqCst)
}
