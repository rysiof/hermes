//! The task watchdog with a hardware watchdog behind it, here one that only counts. So what's being
//! tested is when it gets fed, which is what makes a real one reset the machine.
#![no_std]
#![no_main]

mod common;

use common::until;
use core::sync::atomic::{AtomicI32, AtomicU32, Ordering::SeqCst};
use hermes::task_wdt::{self, Channel, HwWatchdog, TaskWdtError};
use hermes::thread::sleep;

struct Counting {
    started_with: AtomicU32,
    feeds: AtomicU32,
    refuse: AtomicI32,
}

impl HwWatchdog for Counting {
    fn start(&self, timeout_ms: u32) -> Result<(), i32> {
        match self.refuse.swap(0, SeqCst) {
            0 => {
                self.started_with.store(timeout_ms, SeqCst);
                Ok(())
            }
            code => Err(code),
        }
    }

    fn feed(&self) {
        self.feeds.fetch_add(1, SeqCst);
    }
}

static HARDWARE: Counting = Counting {
    started_with: AtomicU32::new(0),
    feeds: AtomicU32::new(0),
    refuse: AtomicI32::new(0),
};

static FIRED: AtomicU32 = AtomicU32::new(0);

fn note(_: Channel) {
    FIRED.fetch_add(1, SeqCst);
}

/// How many feeds happen over a stretch of time.
fn feeds_during(ms: u64) -> u32 {
    let before = HARDWARE.feeds.load(SeqCst);
    sleep(ms);
    HARDWARE.feeds.load(SeqCst) - before
}

// These go in one case, since the watchdog can only start once.
hermes::ktest! {
    // verifies: HRM-WDT-004
    fn the_hardware_is_fed_only_while_nothing_is_late() {
        HARDWARE.refuse.store(-7, SeqCst);
        assert_eq!(task_wdt::init(Some(&HARDWARE)), Err(TaskWdtError::Hardware(-7)));
        assert_eq!(task_wdt::init(Some(&HARDWARE)), Ok(()));
        // 100 ms and 20 ms of grace, by the defaults.
        assert_eq!(HARDWARE.started_with.load(SeqCst), 120);
        assert_eq!(task_wdt::init(Some(&HARDWARE)), Err(TaskWdtError::AlreadyStarted));

        // The timer feeds it, with no channels to speak of.
        until(|| HARDWARE.feeds.load(SeqCst) >= 3);

        // Channel timeouts longer than its window don't make it wait that long. In 450 ms that's 4
        // feeds if nothing's slowed down, and it would be none if it were waiting for the channel.
        let quiet = task_wdt::add(10_000, Some(note)).unwrap();
        assert!(feeds_during(450) >= 2);

        // A task's feed is a sign of life too.
        let before = HARDWARE.feeds.load(SeqCst);
        task_wdt::feed(quiet).unwrap();
        assert!(HARDWARE.feeds.load(SeqCst) > before);

        // A late channel stops it, for as long as it's late: this is how a callback that does
        // nothing about it ends in a reset anyway.
        let late = task_wdt::add(10, Some(note)).unwrap();
        until(|| FIRED.load(SeqCst) == 1);
        sleep(5);
        assert_eq!(feeds_during(300), 0);
        task_wdt::feed(quiet).unwrap();
        assert_eq!(feeds_during(50), 0);

        // Feeding the late one gets things going again.
        task_wdt::feed(late).unwrap();
        task_wdt::delete(late).unwrap();
        assert!(feeds_during(450) >= 2);

        // And deleting it does too.
        let late = task_wdt::add(10, Some(note)).unwrap();
        let fired = FIRED.load(SeqCst);
        until(|| FIRED.load(SeqCst) > fired);
        sleep(5);
        assert_eq!(feeds_during(300), 0);
        task_wdt::delete(late).unwrap();
        assert!(feeds_during(450) >= 2);
        task_wdt::delete(quiet).unwrap();
    }
}

hermes::ktest_main!("task_wdt_hw");
