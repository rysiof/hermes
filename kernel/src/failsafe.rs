//! A failsafe supervisor for a flight controller: the decisions are `hermes_kcore::failsafe`'s, and this
//! gives them a clock, and a task watchdog channel for the control loop, so that a loop that stops
//! altogether, which then can't say so itself, still stops the motors.
//!
//! ```ignore
//! failsafe::start(Config::DEFAULT, 10, stop_motors)?;   // the loop has 10 ms each time round
//! loop {
//!     if let Ok(Event::Frame(frame)) = receiver.read_console(..) { failsafe::rc_frame(frame.failsafe); }
//!     match failsafe::loop_done() {
//!         Action::Fly => mix(sticks),
//!         Action::Hold { throttle } | Action::Land { throttle } => mix(level(throttle)),
//!         Action::Stop => stop_motors(Action::Stop),
//!     }
//! }
//! ```
//!
//! `safe` is called from the watchdog's timer interrupt, with the kernel lock held, when the loop's
//! late: it has to be quick, and only drive outputs. Everything else here is for the loop's own thread.

use crate::lock::{KCell, KernelGuard};
use crate::task_wdt::{self, Channel, TaskWdtError};
use crate::time;
use hermes_kcore::failsafe::Supervisor;
pub use hermes_kcore::failsafe::{Action, Causes, Config, Status};

struct State {
    supervisor: Supervisor,
    channel: Option<Channel>,
    safe: Option<fn(Action)>,
}

static STATE: KCell<State> = KCell::new(State {
    supervisor: Supervisor::new(Config::DEFAULT),
    channel: None,
    safe: None,
});

fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    let mut guard = KernelGuard::lock();
    f(STATE.get(&mut guard.token))
}

/// The watchdog's: the loop's missed its deadline.
fn on_late(_channel: Channel) {
    let (action, safe) = with(|state| {
        state.supervisor.loop_late();
        (state.supervisor.action_now(), state.safe)
    });
    if let Some(safe) = safe {
        safe(action);
    }
}

/// Starts supervising, with `loop_deadline_ms` for each time round the loop, and `safe` to drive the
/// outputs from the watchdog if it's late. Starts stopped, as nothing's been heard from the receiver.
pub fn start(config: Config, loop_deadline_ms: u32, safe: fn(Action)) -> Result<(), TaskWdtError> {
    with(|state| {
        state.supervisor = Supervisor::new(config);
        state.safe = Some(safe);
    });
    let channel = task_wdt::add(loop_deadline_ms, Some(on_late))?;
    let old = with(|state| state.channel.replace(channel));
    if let Some(old) = old {
        let _ = task_wdt::delete(old);
    }
    Ok(())
}

/// Stops supervising the loop, as when landed and done.
pub fn stop() {
    if let Some(channel) = with(|state| state.channel.take()) {
        let _ = task_wdt::delete(channel);
    }
}

/// A good RC frame has come, with the receiver's failsafe flag.
pub fn rc_frame(receiver_failsafe: bool) {
    let now = time::uptime_millis();
    with(|state| state.supervisor.rc_frame(now, receiver_failsafe));
}

pub fn gnss_fix() {
    let now = time::uptime_millis();
    with(|state| state.supervisor.gnss_fix(now));
}

/// The loop's been round once, in time: feeds its watchdog, and says what the outputs are to do.
pub fn loop_done() -> Status {
    let channel = with(|state| state.channel);
    if let Some(channel) = channel {
        // A deleted channel just means nothing's watching any more.
        let _ = task_wdt::feed(channel);
    }
    status()
}

/// Says what the outputs are to do, without feeding anything.
pub fn status() -> Status {
    let now = time::uptime_millis();
    with(|state| state.supervisor.update(now))
}

/// Arms, if nothing's wrong and, after a stop, it's been disarmed since. Says whether it's armed.
pub fn arm() -> bool {
    let now = time::uptime_millis();
    with(|state| state.supervisor.arm(now))
}

pub fn disarm() {
    with(|state| state.supervisor.disarm());
}

/// A late loop's been dealt with: it still has to be disarmed and armed again to fly.
pub fn loop_recovered() {
    with(|state| state.supervisor.loop_recovered());
}
