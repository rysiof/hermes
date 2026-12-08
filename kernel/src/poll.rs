//! Waiting for any of several things at once, after Zephyr's `k_poll`.
//!
//! ```ignore
//! let mut events = [
//!     PollEvent::semaphore(&ROOM),
//!     PollEvent::queue(&INBOX),
//!     PollEvent::event(&FLAGS, READY | ERROR, EventMode::Any),
//!     PollEvent::signal(&STOP),
//! ];
//! poll(&mut events, Timeout::from_millis(100))?;
//! if events[1].is_ready() {
//!     let message = INBOX.get(Timeout::NoWait);
//! }
//! ```
//!
//! This doesn't take anything, as in Zephyr: it says what's there, and the caller then takes it with
//! `NoWait`. So anyone can get there first. In particular a thread blocked in `take` or `get` gets
//! what arrives before any poller hears of it, since that's handed straight over. The difference
//! from Zephyr is that a poller that finds what woke it has already gone goes back to waiting, for
//! what's left of its time, rather than coming back to say nothing's there. It can still lose a race
//! between coming back and taking, so a `NoWait` that fails means going round again.
//!
//! **A polling thread is on no wait list**, as every thread is on one at most, and has its slot's
//! one link for it. It blocks like a sleeping thread, and what it's waiting for goes in a table, by
//! object address. A semaphore's `give` and so on look there if they didn't hand over directly, which
//! costs one comparison while nobody's polling, and otherwise a look through
//! `CONFIG_POLL_MAX_REGISTERED` entries with interrupts masked. A timeout or anything else ending the
//! wait needs nothing but for the thread to clear its own entries when it runs again. Until then
//! they're harmless: being woken again does nothing to a thread that's ready.

use crate::lock::{KCell, KernelGuard, Token};
use crate::sync::{Event, EventMode, MsgQueue, Queue, Semaphore, Stack, WaitError};
use crate::time::Timeout;
#[cfg(CONFIG_MULTITHREADING)]
use hermes_kcore::poll::PollTable;
use hermes_kcore::sync::event::Wanted;

#[cfg(CONFIG_MULTITHREADING)]
const REGISTERED: usize = hermes_config::POLL_MAX_REGISTERED as usize;

/// Who's waiting: a thread, or a triggered work item by its timeout slot, which is unique to it.
#[cfg(CONFIG_MULTITHREADING)]
#[derive(Clone, Copy, PartialEq, Eq)]
enum Waiter {
    Thread(hermes_kcore::ThreadId),
    #[cfg(CONFIG_WORKQUEUE)]
    Work(usize),
}

#[cfg(CONFIG_MULTITHREADING)]
static TABLE: KCell<PollTable<REGISTERED, Waiter>> = KCell::new(PollTable::new());

/// Why a poll came back with nothing.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PollError {
    /// `NoWait`, and nothing was ready.
    WouldBlock,
    /// The timeout ran out.
    TimedOut,
    /// There was nothing to wait for.
    NoEvents,
    /// `CONFIG_POLL_MAX_REGISTERED` is too few for everything being waited for right now.
    TooMany,
}

impl From<WaitError> for PollError {
    fn from(error: WaitError) -> Self {
        match error {
            WaitError::WouldBlock => Self::WouldBlock,
            WaitError::TimedOut => Self::TimedOut,
        }
    }
}

/// A queue that can be polled for having something in it: [`MsgQueue`], [`Queue`] and [`Stack`].
pub trait PollableQueue: Sync {
    #[doc(hidden)]
    fn poll_key(&'static self) -> usize;
    #[doc(hidden)]
    fn has_data(&'static self, token: &mut Token) -> bool;
}

macro_rules! pollable_queue {
    ($($name:ident),+) => { $(
        impl<T: Copy + Send, const N: usize> PollableQueue for $name<T, N> {
            fn poll_key(&'static self) -> usize {
                self.channel_key()
            }

            fn has_data(&'static self, token: &mut Token) -> bool {
                self.channel_has_data(token)
            }
        }
    )+ };
}

pollable_queue!(MsgQueue, Queue, Stack);

/// Something that's raised, stays raised until reset, and carries a number: Zephyr's `k_poll_signal`.
/// Safe to raise from an interrupt handler. It's only there for polling, since a `Semaphore` or an
/// `Event` is a better thing to wait for by itself.
pub struct PollSignal {
    result: KCell<Option<i32>>,
}

impl PollSignal {
    pub const fn new() -> Self {
        Self {
            result: KCell::new(None),
        }
    }

    /// Raises it, with `result` for whoever looks, replacing any earlier one, and wakes pollers.
    pub fn raise(&'static self, result: i32) {
        let mut guard = KernelGuard::lock();
        *self.result.get(&mut guard.token) = Some(result);
        notify(&mut guard, core::ptr::from_ref(self) as usize, 1);
    }

    /// Lowers it again.
    pub fn reset(&'static self) {
        let mut guard = KernelGuard::lock();
        *self.result.get(&mut guard.token) = None;
    }

    /// What it was raised with, if it's up.
    pub fn check(&'static self) -> Option<i32> {
        let mut guard = KernelGuard::lock();
        *self.result.get(&mut guard.token)
    }
}

impl Default for PollSignal {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone, Copy)]
enum Source {
    Semaphore(&'static Semaphore),
    Queue(&'static dyn PollableQueue),
    Event(&'static Event, u32, EventMode),
    Signal(&'static PollSignal),
}

/// What was found on looking at a [`PollEvent`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PollState {
    NotReady,
    /// The semaphore had a unit.
    SemaphoreAvailable,
    /// The queue had something in it.
    QueueHasData,
    /// The event set had enough of the mask, and this is what of it was set. Still there.
    Event(u32),
    /// The signal was up, with this number.
    Signaled(i32),
}

/// One of the things a [`poll`] waits for, and afterwards what it found there.
#[derive(Clone, Copy)]
pub struct PollEvent {
    source: Source,
    state: PollState,
}

impl PollEvent {
    const fn new(source: Source) -> Self {
        Self {
            source,
            state: PollState::NotReady,
        }
    }

    pub const fn semaphore(semaphore: &'static Semaphore) -> Self {
        Self::new(Source::Semaphore(semaphore))
    }

    pub const fn queue(queue: &'static dyn PollableQueue) -> Self {
        Self::new(Source::Queue(queue))
    }

    /// Ready when the set holds enough of `mask`, as `mode` says. It's left set.
    pub const fn event(event: &'static Event, mask: u32, mode: EventMode) -> Self {
        Self::new(Source::Event(event, mask, mode))
    }

    pub const fn signal(signal: &'static PollSignal) -> Self {
        Self::new(Source::Signal(signal))
    }

    /// What the last poll found.
    pub const fn state(&self) -> PollState {
        self.state
    }

    pub const fn is_ready(&self) -> bool {
        !matches!(self.state, PollState::NotReady)
    }

    fn look(&mut self, token: &mut Token) -> bool {
        self.state = match self.source {
            Source::Semaphore(semaphore) if semaphore.has_units(token) => PollState::SemaphoreAvailable,
            Source::Queue(queue) if queue.has_data(token) => PollState::QueueHasData,
            Source::Event(event, mask, mode) => {
                let wanted = Wanted {
                    mask,
                    mode,
                    consume: false,
                };
                match wanted.matched_by(event.bits_locked(token)) {
                    Some(seen) => PollState::Event(seen),
                    None => PollState::NotReady,
                }
            }
            Source::Signal(signal) => match *signal.result.get(token) {
                Some(result) => PollState::Signaled(result),
                None => PollState::NotReady,
            },
            _ => PollState::NotReady,
        };
        self.is_ready()
    }

    #[cfg(CONFIG_MULTITHREADING)]
    fn registration(&self) -> (usize, u32, EventMode) {
        match self.source {
            Source::Semaphore(semaphore) => (core::ptr::from_ref(semaphore) as usize, 1, EventMode::Any),
            Source::Queue(queue) => (queue.poll_key(), 1, EventMode::Any),
            Source::Event(event, mask, mode) => (core::ptr::from_ref(event) as usize, mask, mode),
            Source::Signal(signal) => (core::ptr::from_ref(signal) as usize, 1, EventMode::Any),
        }
    }
}

/// Looks at them all, and says how many are ready.
fn look_at_all(events: &mut [PollEvent], token: &mut Token) -> usize {
    let mut ready = 0;
    for event in events {
        if event.look(token) {
            ready += 1;
        }
    }
    ready
}

/// Waits up to `timeout` for any of `events` to be ready, and says how many are. Each one's
/// [`PollEvent::state`] tells what's there. Nothing is taken. An interrupt handler can only use
/// `NoWait`.
#[cfg(CONFIG_MULTITHREADING)]
pub fn poll(events: &mut [PollEvent], timeout: Timeout) -> Result<usize, PollError> {
    use crate::thread;
    use hermes_drivers::timer::{SysTimer, Timer};
    if events.is_empty() {
        return Err(PollError::NoEvents);
    }
    let deadline = match timeout {
        Timeout::Ticks(ticks) => Some(crate::time::now().saturating_add(ticks)),
        _ => None,
    };
    let mut guard = KernelGuard::lock();
    loop {
        let ready = look_at_all(events, &mut guard.token);
        if ready > 0 {
            return Ok(ready);
        }
        let left = match (timeout, deadline) {
            (Timeout::NoWait, _) => return Err(PollError::WouldBlock),
            (_, Some(deadline)) => {
                let now = SysTimer::now();
                if now >= deadline {
                    return Err(PollError::TimedOut);
                }
                Timeout::Ticks(deadline - now)
            }
            _ => Timeout::Forever,
        };
        assert!(!crate::irq::in_isr(), "blocking call in an interrupt handler");
        let me = thread::kernel(&mut guard).current();
        TABLE
            .get(&mut guard.token)
            .register(Waiter::Thread(me), events.iter().map(PollEvent::registration))
            .map_err(|_| PollError::TooMany)?;
        thread::block_polling(&mut guard, left);
        // Anything that woke it has taken these off, and a timeout hasn't.
        TABLE.get(&mut guard.token).remove_thread(Waiter::Thread(me));
    }
}

/// Without threads, only an interrupt can change what it's waiting for, so it looks after each one.
#[cfg(not(CONFIG_MULTITHREADING))]
pub fn poll(events: &mut [PollEvent], timeout: Timeout) -> Result<usize, PollError> {
    if events.is_empty() {
        return Err(PollError::NoEvents);
    }
    crate::sync::poll(timeout, |guard| {
        let ready = look_at_all(events, &mut guard.token);
        (ready > 0).then_some(ready)
    })
    .map_err(PollError::from)
}

/// Something at `key` now has this much of what it holds: wakes any thread that was enough for.
#[cfg(CONFIG_MULTITHREADING)]
pub(crate) fn notify(guard: &mut KernelGuard, key: usize, bits: u32) {
    use crate::thread;
    let mut woken = false;
    while let Some(waiter) = TABLE.get(&mut guard.token).take_satisfied(key, bits) {
        match waiter {
            Waiter::Thread(id) => {
                thread::kernel(guard).wake_poller(id);
                woken = true;
            }
            #[cfg(CONFIG_WORKQUEUE)]
            Waiter::Work(slot) => crate::workq::delayed_item(guard, slot).triggered(),
        }
    }
    if woken {
        thread::reschedule_unless_isr();
    }
}

#[cfg(not(CONFIG_MULTITHREADING))]
pub(crate) fn notify(_guard: &mut KernelGuard, _key: usize, _bits: u32) {}

/// A thread ended while it polled takes its registrations with it: left, they'd hold room in the table
/// and wake whatever thread had its slot next.
#[cfg(CONFIG_MULTITHREADING)]
pub(crate) fn thread_ended(guard: &mut KernelGuard, id: hermes_kcore::ThreadId) {
    TABLE.get(&mut guard.token).remove_thread(Waiter::Thread(id));
}

#[cfg(all(CONFIG_WORKQUEUE, CONFIG_MULTITHREADING))]
mod triggered;
#[cfg(all(CONFIG_WORKQUEUE, CONFIG_MULTITHREADING))]
pub use triggered::{TriggerError, TriggeredWork};
