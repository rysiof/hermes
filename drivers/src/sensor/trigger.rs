//! Getting from a sensor's interrupt to a thread. A part's on a bus, which an interrupt handler can't
//! wait for, so the handler only notes that the sensor wants seeing to and asks the kernel to run
//! `run_pending` soon, on its system work queue. That's one work item for every sensor, and a bit
//! each, so however many interrupt, and however often, nothing's lost and nothing's queued twice.

use crate::bus::IrqCell;
use hermes_config::SENSOR_TRIGGER_SLOTS;

const SLOTS: usize = SENSOR_TRIGGER_SLOTS as usize;
const _: () = assert!(SLOTS <= 32, "a slot is a bit of a u32");

unsafe extern "Rust" {
    /// Has the kernel call `run_pending` from a thread, soon. Can be called from a handler.
    safe fn hermes_sensor_defer();
}

/// What's seen to in a thread, once the interrupt that asked for it has gone.
pub trait Deferred: Sync {
    fn run(&'static self);
}

struct Table {
    slots: [Option<&'static dyn Deferred>; SLOTS],
    pending: u32,
}

static TABLE: IrqCell<Table> = IrqCell::new(Table {
    slots: [None; SLOTS],
    pending: 0,
});

/// A slot for a sensor that interrupts. `None` if there are `SENSOR_TRIGGER_SLOTS` already.
pub fn register(deferred: &'static dyn Deferred) -> Option<u8> {
    TABLE.with(|table| {
        let free = table.slots.iter().position(Option::is_none)?;
        table.slots[free] = Some(deferred);
        Some(free as u8)
    })
}

/// From the interrupt handler: this one wants seeing to.
pub fn raise(slot: u8) {
    TABLE.with(|table| table.pending |= 1 << slot);
    hermes_sensor_defer();
}

/// From the kernel's thread: sees to everything raised since last time, each once, lowest slot
/// first. What's raised while this runs is seen to by the next run, which raising asked for.
pub fn run_pending() {
    let (pending, slots) = TABLE.with(|table| (core::mem::take(&mut table.pending), table.slots));
    for (slot, deferred) in slots.iter().enumerate() {
        if pending & 1 << slot != 0
            && let Some(deferred) = deferred
        {
            deferred.run();
        }
    }
}
