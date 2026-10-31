//! A record of what the kernel did, in a ring of binary records, from hooks in the context switch and
//! interrupt paths.
//!
//! ```ignore
//! hermes::tracing::event(MY_MARKER, value);
//! while let Some(record) = hermes::tracing::next() {
//!     send_to_host(&record.to_bytes());
//! }
//! ```
//!
//! A little of Zephyr's `subsys/tracing`: there's no CTF, nor anything for the rest of its hooks.

use crate::lock::{KCell, KernelGuard};
#[cfg(CONFIG_MULTITHREADING)]
use hermes_kcore::ThreadId;
use hermes_kcore::trace::TraceRing;
pub use hermes_kcore::trace::{Event, Record};

const RECORDS: usize = hermes_config::TRACING_BUFFER_RECORDS as usize;

static RING: KCell<TraceRing<RECORDS>> = KCell::new(TraceRing::new());

fn add(event: Event) {
    // Interrupt handlers and switches can be nested in anything, so it takes the lock itself.
    let time = crate::timing::counter_low();
    let mut guard = KernelGuard::lock();
    RING.get(&mut guard.token).push(Record { time, event });
}

/// The CPU is going from one thread to another. Not called if it's staying where it is.
#[cfg(CONFIG_MULTITHREADING)]
pub(crate) fn on_switch(from: Option<ThreadId>, to: ThreadId) {
    if from != Some(to) {
        add(Event::ThreadSwitch {
            from: from.map(|id| id.0),
            to: to.0,
        });
    }
}

pub(crate) fn on_irq_enter(line: u32) {
    add(Event::IrqEnter { line });
}

pub(crate) fn on_irq_exit(line: u32) {
    add(Event::IrqExit { line });
}

/// Adds a marker of the application's own. Safe anywhere.
pub fn event(id: u16, value: u32) {
    add(Event::User { id, value });
}

/// Takes out the oldest record there is.
pub fn next() -> Option<Record> {
    let mut guard = KernelGuard::lock();
    RING.get(&mut guard.token).pop()
}

/// How many records have been lost since last cleared, for being overtaken by `CONFIG_TRACING_BUFFER_RECORDS`
/// newer ones.
pub fn lost() -> u32 {
    let mut guard = KernelGuard::lock();
    RING.get(&mut guard.token).lost()
}

/// Throws away everything, and the count of what's lost.
pub fn clear() {
    let mut guard = KernelGuard::lock();
    RING.get(&mut guard.token).clear();
}
