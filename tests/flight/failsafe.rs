//! The failsafe supervisor on the kernel's clock: a link that goes holds, lands and stops; a control loop
//! that stops being fed is caught by its task watchdog channel, from the timer's interrupt, which drives the
//! outputs to stop by itself; and nothing flies again without a disarm and an arm, with all well.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicU32, Ordering::SeqCst};
use hermes::failsafe::{self, Action, Causes, Config};
use hermes::thread::sleep;
#[cfg(not(target_has_atomic = "ptr"))]
use hermes_arch_api::atomic::*;

const CONFIG: Config = Config {
    rc_timeout_ms: 100,
    gnss_timeout_ms: None,
    hold_ms: 600,
    land_ms: 300,
    recover_ms: 200,
    hover_throttle: 500,
    land_throttle: 350,
};

/// How many times the watchdog has driven the outputs, and to what.
static SAFE_CALLS: AtomicU32 = AtomicU32::new(0);
static SAFE_STOPPED: AtomicU32 = AtomicU32::new(0);

fn safe(action: Action) {
    SAFE_CALLS.fetch_add(1, SeqCst);
    if action == Action::Stop {
        SAFE_STOPPED.fetch_add(1, SeqCst);
    }
}

/// The loop, at 10 ms a time round, for `ms`, with a frame every other time if `link`.
/// For `ms` of the kernel's clock, not a count of 10 ms sleeps, each of which can run long on a busy host:
/// sixty of them adding up past a window is a test of the host.
fn fly_for(ms: u64, link: bool) -> failsafe::Status {
    let mut status = failsafe::loop_done();
    let end = hermes::time::uptime_millis() + ms;
    let mut round = 0;
    while hermes::time::uptime_millis() < end {
        if link && round % 2 == 0 {
            failsafe::rc_frame(false);
        }
        round += 1;
        sleep(10.min(end.saturating_sub(hermes::time::uptime_millis())).max(1));
        status = failsafe::loop_done();
    }
    status
}

fn armed_and_flying() {
    fly_for(300, true);
    if !failsafe::arm() {
        failsafe::disarm();
        fly_for(300, true);
        assert!(failsafe::arm(), "{:?}", failsafe::status());
    }
    assert_eq!(fly_for(50, true).action, Action::Fly);
}

hermes::ktest! {
    fn a_lost_link_holds_then_lands_then_stops() {
        failsafe::start(CONFIG, 50, safe).unwrap();
        // Nothing heard yet, so stopped, and arming is refused.
        assert_eq!(failsafe::loop_done().action, Action::Stop);
        assert!(!failsafe::arm());
        armed_and_flying();
        // The link goes. Within its timeout and a time round, it's holding.
        let status = fly_for(150, false);
        assert_eq!(status.action, Action::Hold { throttle: 500 });
        assert!(status.causes.contains(Causes::RC_LOST));
        assert_eq!(fly_for(600, false).action, Action::Land { throttle: 350 });
        assert_eq!(fly_for(350, false).action, Action::Stop);
        // A link that comes back doesn't start the motors.
        assert_eq!(fly_for(500, true).action, Action::Stop);
        assert_eq!(SAFE_CALLS.load(SeqCst), 0, "the loop was never late");
        failsafe::stop();
    }

    fn a_glitch_comes_back_after_good_frames_for_long_enough() {
        failsafe::start(CONFIG, 50, safe).unwrap();
        armed_and_flying();
        assert_eq!(fly_for(150, false).action, Action::Hold { throttle: 500 });
        assert_eq!(fly_for(100, true).action, Action::Hold { throttle: 500 });
        assert_eq!(fly_for(150, true).action, Action::Fly);
        failsafe::stop();
    }

    fn the_receivers_own_failsafe_is_a_lost_link() {
        failsafe::start(CONFIG, 50, safe).unwrap();
        armed_and_flying();
        failsafe::rc_frame(true);
        let status = failsafe::loop_done();
        assert_eq!(status.action, Action::Hold { throttle: 500 });
        assert!(status.causes.contains(Causes::RC_FAILSAFE));
        failsafe::stop();
    }

    fn a_loop_that_stops_is_stopped_by_its_watchdog() {
        failsafe::start(CONFIG, 50, safe).unwrap();
        armed_and_flying();
        let before = SAFE_STOPPED.load(SeqCst);
        // Nothing feeds it for four times its deadline: the watchdog's timer has to act alone.
        sleep(200);
        assert!(SAFE_STOPPED.load(SeqCst) > before, "the watchdog never drove the outputs");
        let status = failsafe::status();
        assert_eq!(status.action, Action::Stop);
        assert!(status.causes.contains(Causes::LOOP_LATE));
        // Going round again, with a link, doesn't undo that.
        assert_eq!(fly_for(300, true).action, Action::Stop);
        failsafe::loop_recovered();
        assert!(!failsafe::arm());
        failsafe::disarm();
        assert!(failsafe::arm());
        assert_eq!(fly_for(50, true).action, Action::Fly);
        failsafe::stop();
        // With the channel gone, nothing's late any more.
        let calls = SAFE_CALLS.load(SeqCst);
        sleep(200);
        assert_eq!(SAFE_CALLS.load(SeqCst), calls);
    }
}

hermes::ktest_main!("failsafe");
