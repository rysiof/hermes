//! Device power states, and runtime power management.
#![no_std]
#![no_main]

#[allow(dead_code)]
mod common;

use common::*;
use core::sync::atomic::{AtomicU32, Ordering::SeqCst};
use hermes::irq;
use hermes::pm::device::{resume, runtime_get, runtime_put, state, suspend};
use hermes::pm::{PmAction::*, PmError, PowerState, PowerState::*};

fn during() -> PowerState {
    PowerState::from_raw(SEEN_DURING.load(SeqCst))
}

static IN_HANDLER: AtomicU32 = AtomicU32::new(0);
static HANDLER_RESULT: AtomicU32 = AtomicU32::new(0);

fn calls_pm_in_handler() {
    IN_HANDLER.fetch_add(1, SeqCst);
    let refused = suspend(&SOLO) == Err(PmError::InInterrupt)
        && resume(&SOLO) == Err(PmError::InInterrupt)
        && runtime_get(&SOLO) == Err(PmError::InInterrupt)
        && runtime_put(&SOLO) == Err(PmError::InInterrupt)
        && state(&SOLO) == Active;
    HANDLER_RESULT.store(u32::from(refused), SeqCst);
}

hermes::ktest! {
    fn starts_active() {
        fresh();
        for device in all_devices() {
            assert!(device.is_ready() , "{}", device.path());
            assert_eq!(state(device), Active);
        }
    }

    fn suspend_and_resume() {
        fresh();
        suspend(&SOLO).unwrap();
        assert_eq!(state(&SOLO), Suspended);
        take_log(&[event(&PROBE_SOLO, Suspend)]);
        resume(&SOLO).unwrap();
        assert_eq!(state(&SOLO), Active);
        take_log(&[event(&PROBE_SOLO, Resume)]);
    }

    fn doing_it_twice_calls_the_driver_once() {
        fresh();
        suspend(&SOLO).unwrap();
        suspend(&SOLO).unwrap();
        take_log(&[event(&PROBE_SOLO, Suspend)]);
        resume(&SOLO).unwrap();
        resume(&SOLO).unwrap();
        take_log(&[event(&PROBE_SOLO, Resume)]);
    }

    fn the_transition_shows_while_the_callback_runs() {
        fresh();
        suspend(&SOLO).unwrap();
        assert_eq!(during(), Suspending);
        resume(&SOLO).unwrap();
        assert_eq!(during(), Resuming);
    }

    fn a_refusing_driver_leaves_it_as_it_was() {
        fresh();
        PROBE_SOLO.fail_next(Suspend, -11);
        assert_eq!(suspend(&SOLO), Err(PmError::Driver(-11)));
        assert_eq!(state(&SOLO), Active);
        suspend(&SOLO).unwrap();
        PROBE_SOLO.fail_next(Resume, -12);
        assert_eq!(resume(&SOLO), Err(PmError::Driver(-12)));
        assert_eq!(state(&SOLO), Suspended);
    }

    fn a_driver_with_no_callback_cant_be_asked() {
        fresh();
        assert_eq!(suspend(&LEAF_PLAIN), Err(PmError::NotSupported));
        assert_eq!(resume(&LEAF_PLAIN), Err(PmError::NotSupported));
        assert_eq!(state(&LEAF_PLAIN), Active);
    }

    fn runtime_counts_holds() {
        fresh();
        runtime_get(&SOLO).unwrap();
        runtime_get(&SOLO).unwrap();
        assert_eq!(SOLO.usage(), 2);
        runtime_put(&SOLO).unwrap();
        assert_eq!(state(&SOLO), Active, "one hold is left");
        take_log(&[]);
        runtime_put(&SOLO).unwrap();
        assert_eq!(SOLO.usage(), 0);
        assert_eq!(state(&SOLO), Suspended, "the last hold went");
        take_log(&[event(&PROBE_SOLO, Suspend)]);
        runtime_get(&SOLO).unwrap();
        assert_eq!(state(&SOLO), Active, "the first hold wakes it");
        take_log(&[event(&PROBE_SOLO, Resume)]);
        runtime_put(&SOLO).unwrap();
    }

    fn more_puts_than_gets_are_refused() {
        fresh();
        assert_eq!(runtime_put(&SOLO), Err(PmError::NotHeld));
        assert_eq!(SOLO.usage(), 0);
        assert_eq!(state(&SOLO), Active);
    }

    fn suspend_is_refused_while_held() {
        fresh();
        runtime_get(&SOLO).unwrap();
        assert_eq!(suspend(&SOLO), BUSY);
        assert_eq!(state(&SOLO), Active);
        runtime_put(&SOLO).unwrap();
    }

    fn a_hold_keeps_its_chain_of_domains_on() {
        fresh();
        suspend(&LEAF_B).unwrap();
        suspend(&LEAF_C).unwrap();
        suspend(pd_inner()).unwrap();
        suspend(&LEAF_A).unwrap();
        // Can't go while leaf_plain is awake, having no way of being told to sleep.
        assert_eq!(suspend(pd_top()), BUSY);
        clear_log();
        runtime_get(&LEAF_B).unwrap();
        assert_eq!(state(pd_inner()), Active);
        take_log(&[event(&PROBE_B, Resume)]);
        assert_eq!(pd_inner().usage(), 1);
        assert_eq!(pd_top().usage(), 1);
        runtime_get(&LEAF_C).unwrap();
        assert_eq!(pd_inner().usage(), 2);
        assert_eq!(pd_top().usage(), 1, "the inner domain counts once");
        runtime_put(&LEAF_B).unwrap();
        assert_eq!(state(pd_inner()), Active, "leaf_c still needs it");
        runtime_put(&LEAF_C).unwrap();
        assert_eq!(state(pd_inner()), Suspended, "nothing needs it now");
        assert_eq!(pd_top().usage(), 0);
        assert_eq!(state(pd_top()), Active, "leaf_plain is awake below it");
    }

    fn a_child_cant_resume_on_its_own_under_a_sleeping_domain() {
        fresh();
        suspend(&LEAF_B).unwrap();
        suspend(&LEAF_C).unwrap();
        suspend(pd_inner()).unwrap();
        assert_eq!(resume(&LEAF_B), Err(PmError::DomainNotActive));
        assert_eq!(state(&LEAF_B), Suspended);
    }

    fn a_failed_get_gives_back_what_it_took() {
        fresh();
        suspend(&LEAF_B).unwrap();
        suspend(&LEAF_C).unwrap();
        suspend(pd_inner()).unwrap();
        PROBE_B.fail_next(Resume, -13);
        assert_eq!(runtime_get(&LEAF_B), Err(PmError::Driver(-13)));
        assert_eq!(LEAF_B.usage(), 0);
        assert_eq!(pd_inner().usage(), 0);
        assert_eq!(pd_top().usage(), 0);
        assert_eq!(state(&LEAF_B), Suspended);
        assert_eq!(state(pd_inner()), Suspended, "nothing needs it now");
    }

    fn a_failed_put_lets_go_all_the_same() {
        fresh();
        runtime_get(&SOLO).unwrap();
        PROBE_SOLO.fail_next(Suspend, -14);
        assert_eq!(runtime_put(&SOLO), Err(PmError::Driver(-14)));
        assert_eq!(SOLO.usage(), 0);
        assert_eq!(state(&SOLO), Active);
    }

    fn interrupt_handlers_are_refused() {
        fresh();
        irq::connect(irq::SOFT_LINE, 1, calls_pm_in_handler).unwrap();
        irq::raise_soft();
        hermes::time::sleep(10);
        irq::disconnect(irq::SOFT_LINE);
        assert_eq!(IN_HANDLER.load(SeqCst), 1);
        assert_eq!(HANDLER_RESULT.load(SeqCst), 1);
        assert_eq!(state(&SOLO), Active);
    }

    fn devices_that_arent_running_cant_be_changed() {
        assert_eq!(suspend(&NEVER_READY), Err(PmError::NotReady));
        assert_eq!(resume(&NEVER_READY), Err(PmError::NotReady));
        assert_eq!(runtime_get(&NEVER_READY), Err(PmError::NotReady));
        assert_eq!(runtime_put(&NEVER_READY), Err(PmError::NotReady));
        assert_eq!(hermes::pm::domain::turn_off(&NEVER_READY), Err(PmError::NotReady));
        assert_eq!(hermes::pm::domain::turn_on(&NEVER_READY), Err(PmError::NotReady));
    }
}

fn never_ready_init(_device: &'static hermes::device::Device) -> Result<(), i32> {
    Err(-1)
}

hermes::device_define!(
    NEVER_READY,
    node = hermes_dt::labels::never_ready,
    level = Early,
    init = never_ready_init,
    pm = probe_action,
    api = &PROBE_NEVER
);
static PROBE_NEVER: Probe = Probe::new(9);

#[cfg(CONFIG_WORKQUEUE)]
mod asynchronous {
    use super::*;
    use hermes::pm::device::runtime_put_async;

    /// Lets the system work queue run, as it needs to be asked to on a board with no threads.
    fn wait(ms: u64) {
        let end = hermes::time::now() + hermes::time::millis_to_ticks(ms);
        while hermes::time::now() < end {
            hermes::time::sleep(1);
            #[cfg(not(CONFIG_MULTITHREADING))]
            hermes::workq::run_pending();
        }
    }

    hermes::ktest! {
        fn an_async_put_waits_for_its_time() {
            fresh();
            runtime_get(&LEAF_B).unwrap();
            clear_log();
            runtime_put_async(&LEAF_B, 200).unwrap();
            assert_eq!(state(&LEAF_B), Active, "too soon");
            assert_eq!(LEAF_B.usage(), 0, "not counted as a hold any more");
            assert_eq!(pd_inner().usage(), 1, "its domain is still in use");
            take_log(&[]);
            wait(400);
            assert_eq!(state(&LEAF_B), Suspended);
            assert_eq!(pd_inner().usage(), 0);
            take_log(&[event(&PROBE_B, Suspend)]);
        }

        fn a_get_cancels_an_async_put() {
            fresh();
            runtime_get(&SOLO).unwrap();
            clear_log();
            runtime_put_async(&SOLO, 100).unwrap();
            runtime_get(&SOLO).unwrap();
            assert_eq!(SOLO.usage(), 1);
            wait(250);
            assert_eq!(state(&SOLO), Active, "the suspend was cancelled");
            take_log(&[]);
            runtime_put(&SOLO).unwrap();
            assert_eq!(state(&SOLO), Suspended);
        }

        fn an_async_put_isnt_a_way_around_counting() {
            fresh();
            assert_eq!(runtime_put_async(&SOLO, 10), Err(PmError::NotHeld));
            runtime_get(&SOLO).unwrap();
            runtime_put_async(&SOLO, 10).unwrap();
            assert_eq!(runtime_put(&SOLO), Err(PmError::NotHeld));
            assert_eq!(runtime_put_async(&SOLO, 10), Err(PmError::NotHeld));
            wait(100);
            assert_eq!(state(&SOLO), Suspended);
        }

        fn two_devices_each_keep_their_own_time() {
            fresh();
            runtime_get(&SOLO).unwrap();
            runtime_get(&LEAF_A).unwrap();
            runtime_put_async(&LEAF_A, 600).unwrap();
            runtime_put_async(&SOLO, 100).unwrap();
            wait(300);
            assert_eq!(state(&SOLO), Suspended, "the sooner one came due");
            assert_eq!(state(&LEAF_A), Active, "the later one hasn't");
            wait(500);
            assert_eq!(state(&LEAF_A), Suspended);
        }
    }
}

#[cfg(CONFIG_MULTITHREADING)]
mod threads {
    use super::*;
    use core::sync::atomic::AtomicBool;
    use hermes::thread;

    static STARTED: AtomicBool = AtomicBool::new(false);
    static HOLDER_DONE: AtomicBool = AtomicBool::new(false);

    /// Takes a hold, with a callback that blocks in the middle of a resume.
    fn holder() {
        STARTED.store(true, SeqCst);
        runtime_get(&LEAF_C).unwrap();
        HOLDER_DONE.store(true, SeqCst);
    }

    hermes::thread!(HOLDER, stack = 4096, priority = 5, holder);

    hermes::ktest! {
        fn operations_happen_one_at_a_time() {
            fresh();
            suspend(&LEAF_C).unwrap();
            clear_log();
            SLOW_RESUME.store(true, SeqCst);
            HOLDER.start();
            // The holder runs at once and blocks inside the driver, with the state in transition.
            while !STARTED.load(SeqCst) {
                thread::yield_now();
            }
            assert_eq!(state(&LEAF_C), Resuming);
            assert!(!HOLDER_DONE.load(SeqCst));
            // This has to wait for that to finish, and then sees the finished hold.
            runtime_get(&LEAF_C).unwrap();
            assert!(HOLDER_DONE.load(SeqCst));
            assert_eq!(LEAF_C.usage(), 2);
            assert_eq!(state(&LEAF_C), Active);
            // The system went idle during all that, which is no time to change devices under a
            // driver part way through something.
            take_log(&[event(&PROBE_C, Resume)]);
            runtime_put(&LEAF_C).unwrap();
            runtime_put(&LEAF_C).unwrap();
            SLOW_RESUME.store(false, SeqCst);
        }
    }
}

hermes::ktest_main!("pm_device");
