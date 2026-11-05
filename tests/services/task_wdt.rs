//! The task watchdog's channels, each timed against a kernel timer. Times here are only bounded from
//! below, and from above by something generous, as the host can stall a QEMU for a while.
#![no_std]
#![no_main]

#[macro_use]
mod common;

use common::{in_interrupt, until};
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering::SeqCst};
use hermes::irq;
use hermes::task_wdt::{self, Channel, TaskWdtError};
use hermes::thread::sleep;
use hermes::time::{millis_to_ticks, now};

workers!(P5 5);

static FIRED: AtomicU32 = AtomicU32::new(0);
static FIRED_AT: AtomicU32 = AtomicU32::new(0);
static IN_HANDLER: AtomicBool = AtomicBool::new(false);

fn note(_: Channel) {
    IN_HANDLER.store(irq::in_isr(), SeqCst);
    FIRED_AT.store(now() as u32, SeqCst);
    FIRED.fetch_add(1, SeqCst);
}

fn reset_notes() {
    FIRED.store(0, SeqCst);
    FIRED_AT.store(0, SeqCst);
    IN_HANDLER.store(false, SeqCst);
}

// Only one case can run at a time and each deletes what it adds, so they don't get in each other's way.

hermes::ktest! {
    // verifies: HRM-WDT-003
    fn a_missed_feed_gets_the_callback_once_from_the_timer() {
        reset_notes();
        let start = now();
        let channel = task_wdt::add(30, Some(note)).unwrap();
        until(|| FIRED.load(SeqCst) > 0);
        assert!(u64::from(FIRED_AT.load(SeqCst)) - start >= millis_to_ticks(30));
        assert!(IN_HANDLER.load(SeqCst));
        // It's gone quiet until something's done about it.
        sleep(100);
        assert_eq!(FIRED.load(SeqCst), 1);
        task_wdt::delete(channel).unwrap();
    }
}

hermes::ktest! {
    // verifies: HRM-WDT-003
    fn feeding_keeps_it_away_and_stopping_doesnt() {
        reset_notes();
        let channel = task_wdt::add(200, Some(note)).unwrap();
        let start = now();
        // Six timeouts' worth. A feed that did nothing would be found out by the first of them.
        while now() - start < millis_to_ticks(1200) {
            task_wdt::feed(channel).unwrap();
            assert_eq!(FIRED.load(SeqCst), 0);
            sleep(10);
        }
        let fed_last = now();
        task_wdt::feed(channel).unwrap();
        until(|| FIRED.load(SeqCst) > 0);
        assert!(u64::from(FIRED_AT.load(SeqCst)) - fed_last >= millis_to_ticks(200));
        task_wdt::delete(channel).unwrap();
    }
}

hermes::ktest! {
    // verifies: HRM-WDT-003
    fn a_late_channel_fed_is_timed_again() {
        reset_notes();
        let channel = task_wdt::add(20, Some(note)).unwrap();
        until(|| FIRED.load(SeqCst) == 1);
        // Nothing else is running, so the timer is only for this.
        task_wdt::feed(channel).unwrap();
        until(|| FIRED.load(SeqCst) == 2);
        task_wdt::delete(channel).unwrap();
    }
}

mod many {
    use super::*;
    pub static SHORT: AtomicU32 = AtomicU32::new(0);
    pub static LONG: AtomicU32 = AtomicU32::new(0);
    pub static FED: AtomicU32 = AtomicU32::new(0);
    pub static FIRST: AtomicU32 = AtomicU32::new(0);
    pub fn short(_: Channel) {
        let _ = FIRST.compare_exchange(0, 1, SeqCst, SeqCst);
        SHORT.fetch_add(1, SeqCst);
    }
    pub fn long(_: Channel) {
        let _ = FIRST.compare_exchange(0, 2, SeqCst, SeqCst);
        LONG.fetch_add(1, SeqCst);
    }
    pub fn fed(_: Channel) {
        FED.fetch_add(1, SeqCst);
    }
    pub static STOP: AtomicBool = AtomicBool::new(false);
}

hermes::ktest! {
    // verifies: HRM-WDT-003
    fn each_channel_is_timed_for_itself_by_its_own_thread() {
        use many::*;
        // This thread goes on feeding its channel, on its own schedule, through it all.
        P5.run(|| {
            let channel = task_wdt::add(150, Some(fed)).unwrap();
            while !STOP.load(SeqCst) {
                task_wdt::feed(channel).unwrap();
                sleep(5);
            }
            task_wdt::delete(channel).unwrap();
        });
        // Longest first, so that it's not just the order they went in.
        let start = now();
        let late = task_wdt::add(120, Some(long)).unwrap();
        let early = task_wdt::add(40, Some(short)).unwrap();
        until(|| SHORT.load(SeqCst) == 1);
        assert!(now() - start >= millis_to_ticks(40));
        // One channel being late doesn't stop the timing of another, which Zephyr's would.
        assert_eq!(LONG.load(SeqCst), 0);
        until(|| LONG.load(SeqCst) == 1);
        assert!(now() - start >= millis_to_ticks(120));
        assert_eq!(FIRST.load(SeqCst), 1);
        sleep(200);
        assert_eq!(FED.load(SeqCst), 0);
        assert_eq!((SHORT.load(SeqCst), LONG.load(SeqCst)), (1, 1));
        STOP.store(true, SeqCst);
        P5.join();
        task_wdt::delete(late).unwrap();
        task_wdt::delete(early).unwrap();
    }
}

hermes::ktest! {
    // verifies: HRM-WDT-003
    fn a_new_channel_sooner_than_the_rest_gets_timed() {
        reset_notes();
        let distant = task_wdt::add(100_000, Some(|_| panic!("far off"))).unwrap();
        let start = now();
        let soon = task_wdt::add(20, Some(note)).unwrap();
        until(|| FIRED.load(SeqCst) == 1);
        assert!(now() - start < millis_to_ticks(5000));
        task_wdt::delete(soon).unwrap();
        task_wdt::delete(distant).unwrap();
    }
}

hermes::ktest! {
    // verifies: HRM-WDT-003
    fn a_deleted_channel_doesnt_fire_and_its_handle_is_dead() {
        reset_notes();
        let old = task_wdt::add(20, Some(note)).unwrap();
        task_wdt::delete(old).unwrap();
        sleep(60);
        assert_eq!(FIRED.load(SeqCst), 0);
        assert_eq!(task_wdt::feed(old), Err(TaskWdtError::Stale));
        assert_eq!(task_wdt::delete(old), Err(TaskWdtError::Stale));
        // Its slot's next user can't be kept alive by whoever had it before.
        let new = task_wdt::add(40, Some(note)).unwrap();
        assert_eq!(new.index(), old.index());
        assert_eq!(task_wdt::feed(old), Err(TaskWdtError::Stale));
        until(|| FIRED.load(SeqCst) == 1);
        task_wdt::delete(new).unwrap();
    }
}

hermes::ktest! {
    fn there_are_as_many_channels_as_configured() {
        assert_eq!(task_wdt::add(0, Some(note)), Err(TaskWdtError::ZeroTimeout));
        let channels = [
            task_wdt::add(10_000, Some(note)).unwrap(),
            task_wdt::add(10_000, Some(note)).unwrap(),
            task_wdt::add(10_000, Some(note)).unwrap(),
            task_wdt::add(10_000, Some(note)).unwrap(),
        ];
        assert_eq!(task_wdt::add(10_000, Some(note)), Err(TaskWdtError::NoChannels));
        task_wdt::delete(channels[1]).unwrap();
        let again = task_wdt::add(10_000, Some(note)).unwrap();
        task_wdt::delete(again).unwrap();
        task_wdt::delete(channels[0]).unwrap();
        task_wdt::delete(channels[2]).unwrap();
        task_wdt::delete(channels[3]).unwrap();
    }
}

mod from_handler {
    use super::*;
    pub static RESULT: AtomicU32 = AtomicU32::new(0);
    pub fn revive(channel: Channel) {
        // Back to life from its own callback, and goes round again.
        let count = RESULT.fetch_add(1, SeqCst);
        if count < 2 {
            task_wdt::feed(channel).unwrap();
        } else {
            task_wdt::delete(channel).unwrap();
        }
    }
}

hermes::ktest! {
    fn a_callback_can_feed_or_delete_its_channel() {
        use from_handler::*;
        let channel = task_wdt::add(20, Some(revive)).unwrap();
        until(|| RESULT.load(SeqCst) == 3);
        assert_eq!(task_wdt::feed(channel), Err(TaskWdtError::Stale));
        sleep(50);
        assert_eq!(RESULT.load(SeqCst), 3);
    }
}

hermes::ktest! {
    fn a_handler_can_feed() {
        reset_notes();
        static OURS: AtomicU32 = AtomicU32::new(0);
        let channel = task_wdt::add(100, Some(note)).unwrap();
        let start = now();
        // Channel has no atomic form, so this goes by a static the handler can see.
        static mut CHANNEL: Option<Channel> = None;
        // SAFETY: the handler only runs when this thread raises it, after this.
        unsafe { CHANNEL = Some(channel) };
        while now() - start < millis_to_ticks(400) {
            in_interrupt(|| {
                // SAFETY: as above.
                let channel = unsafe { CHANNEL }.unwrap();
                task_wdt::feed(channel).unwrap();
                OURS.fetch_add(1, SeqCst);
            });
            sleep(10);
        }
        assert_eq!(FIRED.load(SeqCst), 0);
        assert!(OURS.load(SeqCst) > 0);
        task_wdt::delete(channel).unwrap();
    }
}

hermes::ktest! {
    fn init_comes_before_anything_else() {
        // Some case has already added a channel, or will: either way, a second start is refused.
        let _ = task_wdt::init(None);
        assert_eq!(task_wdt::init(None), Err(TaskWdtError::AlreadyStarted));
    }
}

hermes::ktest_main!("task_wdt");
