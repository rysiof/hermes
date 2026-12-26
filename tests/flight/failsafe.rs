//! The failsafe supervisor on the kernel's clock: a link that goes holds, lands and stops; a control loop
//! that stops being fed is caught by its task watchdog channel, from the timer's interrupt, which drives the
//! outputs to stop by itself; and nothing flies again without a disarm and an arm, with all well.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicU32, Ordering::SeqCst};
use hermes::failsafe::{self, Action, Causes, Config, Status};
use hermes::thread::sleep;
use hermes::time::uptime_millis;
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

/// The loop's deadline, in ms: what its watchdog is given.
const DEADLINE: u32 = 50;
/// How many times a case the host holds up is begun, before that's a failure.
const TRIES: u32 = 10;

/// The control loop, and when it last fed its watchdog.
///
/// The host can stop QEMU for longer than the deadline, and then the loop is late by the kernel's clock and the
/// watchdog is right to say so. What goes round here gives `None` when a time round really took that long, for
/// [`flown`] to begin the case again. A loop said to be late that wasn't fails the case, as ever.
struct Loop {
    fed: u64,
}

impl Loop {
    /// Whether the watchdog can't yet have had cause to act.
    fn on_time(&self) -> Option<()> {
        (uptime_millis() - self.fed < u64::from(DEADLINE)).then_some(())
    }

    /// Once round.
    fn done(&mut self) -> Option<Status> {
        let now = uptime_millis();
        let status = failsafe::loop_done();
        self.on_time()?;
        self.fed = now;
        Some(status)
    }

    /// Round and round, 10 ms a time, for `ms`, with a frame every other time if `link`.
    /// For `ms` of the kernel's clock, not a count of 10 ms sleeps, each of which can run long on a busy host:
    /// sixty of them adding up past a window is a test of the host.
    fn fly_for(&mut self, ms: u64, link: bool) -> Option<Status> {
        let mut status = self.done()?;
        let end = uptime_millis() + ms;
        let mut round = 0;
        while uptime_millis() < end {
            if link && round % 2 == 0 {
                failsafe::rc_frame(false);
            }
            round += 1;
            sleep(10.min(end.saturating_sub(uptime_millis())).max(1));
            status = self.done()?;
        }
        Some(status)
    }

    fn arm(&self) -> Option<bool> {
        let armed = failsafe::arm();
        self.on_time()?;
        Some(armed)
    }

    fn arm_and_fly(&mut self) -> Option<()> {
        self.fly_for(300, true)?;
        assert!(self.arm()?, "{:?}", failsafe::status());
        assert_eq!(self.fly_for(50, true)?.action, Action::Fly);
        Some(())
    }
}

/// A case, from a supervisor just started, begun again if the host held the loop up past its deadline.
fn flown(case: fn(&mut Loop) -> Option<()>) {
    for _ in 0..TRIES {
        let mut control = Loop { fed: uptime_millis() };
        failsafe::start(CONFIG, DEADLINE, safe).unwrap();
        let done = case(&mut control);
        failsafe::stop();
        if done.is_some() {
            return;
        }
    }
    panic!("the host held the loop up past its deadline in each of {TRIES} tries");
}

hermes::ktest! {
    fn a_lost_link_holds_then_lands_then_stops() {
        flown(|control| {
            let calls = SAFE_CALLS.load(SeqCst);
            // Nothing heard yet, so stopped, and arming is refused.
            assert_eq!(control.done()?.action, Action::Stop);
            assert!(!failsafe::arm());
            control.arm_and_fly()?;
            // The link goes. Within its timeout and a time round, it's holding.
            let status = control.fly_for(150, false)?;
            assert_eq!(status.action, Action::Hold { throttle: 500 });
            assert!(status.causes.contains(Causes::RC_LOST));
            assert_eq!(control.fly_for(600, false)?.action, Action::Land { throttle: 350 });
            assert_eq!(control.fly_for(350, false)?.action, Action::Stop);
            // A link that comes back doesn't start the motors.
            assert_eq!(control.fly_for(500, true)?.action, Action::Stop);
            let called = SAFE_CALLS.load(SeqCst) - calls;
            control.on_time()?;
            assert_eq!(called, 0, "the loop was never late");
            Some(())
        });
    }

    fn a_glitch_comes_back_after_good_frames_for_long_enough() {
        flown(|control| {
            control.arm_and_fly()?;
            assert_eq!(control.fly_for(150, false)?.action, Action::Hold { throttle: 500 });
            assert_eq!(control.fly_for(100, true)?.action, Action::Hold { throttle: 500 });
            assert_eq!(control.fly_for(150, true)?.action, Action::Fly);
            Some(())
        });
    }

    fn the_receivers_own_failsafe_is_a_lost_link() {
        flown(|control| {
            control.arm_and_fly()?;
            failsafe::rc_frame(true);
            let status = control.done()?;
            assert_eq!(status.action, Action::Hold { throttle: 500 });
            assert!(status.causes.contains(Causes::RC_FAILSAFE));
            Some(())
        });
    }

    fn a_loop_that_stops_is_stopped_by_its_watchdog() {
        flown(|control| {
            control.arm_and_fly()?;
            let before = SAFE_STOPPED.load(SeqCst);
            control.on_time()?;
            // Nothing feeds it for four times its deadline: the watchdog's timer has to act alone.
            sleep(200);
            assert!(SAFE_STOPPED.load(SeqCst) > before, "the watchdog never drove the outputs");
            let status = failsafe::status();
            assert_eq!(status.action, Action::Stop);
            assert!(status.causes.contains(Causes::LOOP_LATE));
            // Going round again, with a link, doesn't undo that.
            control.fed = uptime_millis();
            assert_eq!(control.fly_for(300, true)?.action, Action::Stop);
            failsafe::loop_recovered();
            assert!(!failsafe::arm());
            failsafe::disarm();
            assert!(control.arm()?);
            assert_eq!(control.fly_for(50, true)?.action, Action::Fly);
            failsafe::stop();
            // With the channel gone, nothing's late any more.
            let calls = SAFE_CALLS.load(SeqCst);
            sleep(200);
            assert_eq!(SAFE_CALLS.load(SeqCst), calls);
            Some(())
        });
    }
}

hermes::ktest_main!("failsafe");
