//! Sharing something slow to turn on and off, counting who has it: Zephyr's `onoff`, with the rules in
//! `kcore::onoff`, and the running of transitions and telling of clients here, with no lock held.
//!
//! ```ignore
//! fn start(service: &'static OnOff<4>) { turn_it_on(); service.transition_done(0) }
//! fn stop(service: &'static OnOff<4>) { turn_it_off(); service.transition_done(0) }
//! static CLOCK: OnOff<4> = OnOff::new(Transitions { start, stop, reset: None });
//! static READY: Notify = Notify::semaphore(&SEM);
//!
//! READY.start();
//! CLOCK.request(&READY)?;
//! SEM.take(Timeout::Forever)?;  // READY.result() says how it went.
//! CLOCK.release()?;
//! ```
//!
//! A transition, a client's callback or a monitor can be run by whichever thread or handler got there
//! first, and anything that happens during those is picked up by the same loop, so they can make more
//! requests or finish straight away. Everything's fine from a handler, so long as what's
//! in `Transitions` is.

use crate::lock::{KCell, KernelGuard};
use crate::notify::Notify;
use hermes_kcore::onoff::{Manager, Transition, Work};
pub use hermes_kcore::onoff::{OnOffError, State};

/// What makes it go, each of which ends in a call to [`OnOff::transition_done`], then or later.
pub struct Transitions<const Q: usize> {
    pub start: fn(&'static OnOff<Q>),
    pub stop: fn(&'static OnOff<Q>),
    /// With none, a failure lasts for good.
    pub reset: Option<fn(&'static OnOff<Q>)>,
}

#[derive(Clone, Copy)]
struct ClientRef(&'static Notify);

impl PartialEq for ClientRef {
    fn eq(&self, other: &Self) -> bool {
        core::ptr::eq(self.0, other.0)
    }
}

/// How many functions can be watching a service.
const MONITORS: usize = 2;

type Monitor = fn(State, i32);

struct Inner<const Q: usize> {
    manager: Manager<ClientRef, Q>,
    /// A loop is going, which will see to whatever this one has just done.
    busy: bool,
    monitors: [Option<Monitor>; MONITORS],
}

/// A service with room for `Q` clients to be waiting at once.
pub struct OnOff<const Q: usize> {
    transitions: Transitions<Q>,
    inner: KCell<Inner<Q>>,
}

impl<const Q: usize> OnOff<Q> {
    pub const fn new(transitions: Transitions<Q>) -> Self {
        Self {
            transitions,
            inner: KCell::new(Inner {
                manager: Manager::new(),
                busy: false,
                monitors: [None; MONITORS],
            }),
        }
    }

    pub fn state(&'static self) -> State {
        let mut guard = KernelGuard::lock();
        self.inner.get(&mut guard.token).manager.state()
    }

    /// How many clients have it.
    pub fn refs(&'static self) -> u16 {
        let mut guard = KernelGuard::lock();
        self.inner.get(&mut guard.token).manager.refs()
    }

    /// Does what there is to do, until there's nothing, unless something else is already at it.
    fn run(&'static self, mut guard: KernelGuard) {
        {
            let inner = self.inner.get(&mut guard.token);
            if inner.busy {
                return;
            }
            inner.busy = true;
        }
        loop {
            let inner = self.inner.get(&mut guard.token);
            let Some(work) = inner.manager.next_work() else {
                inner.busy = false;
                return;
            };
            let monitors = inner.monitors;
            drop(guard);
            match work {
                Work::Monitors { state, result } => {
                    for monitor in monitors.iter().flatten() {
                        monitor(state, result);
                    }
                }
                Work::Notify { client, result, .. } => {
                    client.0.finalize(result);
                }
                Work::Transition(Transition::Start) => (self.transitions.start)(self),
                Work::Transition(Transition::Stop) => (self.transitions.stop)(self),
                Work::Transition(Transition::Reset) => match self.transitions.reset {
                    Some(reset) => reset(self),
                    // Nothing can put it right, so that's the answer now.
                    None => self.transition_done(-1),
                },
            }
            guard = KernelGuard::lock();
        }
    }

    /// Asks for the service, and `client` hears when it's ready, or how it failed: from here on it's
    /// the client's hold, if its result isn't negative. It can only be waiting for one thing at a time, and
    /// has to have had [`Notify::start`] called.
    pub fn request(&'static self, client: &'static Notify) -> Result<(), OnOffError> {
        let mut guard = KernelGuard::lock();
        self.inner.get(&mut guard.token).manager.request(ClientRef(client))?;
        self.run(guard);
        Ok(())
    }

    /// Lets go of a hold.
    pub fn release(&'static self) -> Result<(), OnOffError> {
        let mut guard = KernelGuard::lock();
        self.inner.get(&mut guard.token).manager.release()?;
        self.run(guard);
        Ok(())
    }

    /// Asks for a failed service to be reset. `client` hears how that went.
    pub fn reset(&'static self, client: &'static Notify) -> Result<(), OnOffError> {
        let mut guard = KernelGuard::lock();
        self.inner.get(&mut guard.token).manager.reset(ClientRef(client))?;
        self.run(guard);
        Ok(())
    }

    /// Takes back a request that hasn't been answered, and says what state it's in. If it was starting,
    /// that goes on, and stops again if nobody's left.
    pub fn cancel(&'static self, client: &'static Notify) -> Result<State, OnOffError> {
        let mut guard = KernelGuard::lock();
        self.inner.get(&mut guard.token).manager.cancel(ClientRef(client))
    }

    /// What the transition functions call. Negative means it failed.
    pub fn transition_done(&'static self, result: i32) {
        let mut guard = KernelGuard::lock();
        self.inner.get(&mut guard.token).manager.complete(result);
        self.run(guard);
    }

    /// Adds a function that's told of every change of state, from wherever that happens.
    pub fn add_monitor(&'static self, monitor: fn(State, i32)) -> Result<(), OnOffError> {
        let mut guard = KernelGuard::lock();
        let inner = self.inner.get(&mut guard.token);
        let slot = inner
            .monitors
            .iter_mut()
            .find(|m| m.is_none())
            .ok_or(OnOffError::TooMany)?;
        *slot = Some(monitor);
        Ok(())
    }
}
