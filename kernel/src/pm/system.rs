//! System power states, entered by the idle thread when nothing's left to do.
//!
//! What a state really does depends on the board, and on QEMU it isn't much: see `docs/DESIGN.md`
//! §7.12. All that's dependable here is the sequence: notifiers are told, devices are suspended,
//! the CPU waits for an interrupt, devices are resumed before that interrupt's handler or anything
//! else runs, and notifiers are told again.

use super::device::{Devices, in_progress};
use super::{SystemState, policy};
use crate::lock::{KCell, KernelGuard};
use crate::{Arch, Cpu};
use core::sync::atomic::{AtomicBool, AtomicU8, Ordering::Relaxed};
#[cfg(not(target_has_atomic = "ptr"))]
use hermes_arch_api::atomic::*;
use hermes_drivers::timer::{SysTimer, TICK_HZ, Timer};
use hermes_kcore::pm::PmError;
use hermes_kcore::pm::policy::ticks_to_us;
use hermes_kcore::pm::tree;

/// Which way a state change is going.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Phase {
    /// About to enter the state, with devices still as they were.
    Entering,
    /// Just left the state, with devices back as they were.
    Exited,
}

/// What a notifier is told.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Change {
    pub state: SystemState,
    pub phase: Phase,
}

/// Told about changes of state. Runs with interrupts masked, in the idle thread or in whichever
/// interrupt handler woke the system, so it can't block.
pub type Notifier = fn(Change);

const NOTIFIERS: usize = hermes_config::PM_MAX_NOTIFIERS as usize;

static TABLE: KCell<[Option<Notifier>; NOTIFIERS]> = KCell::new([None; NOTIFIERS]);
static STATE: AtomicU8 = AtomicU8::new(SystemState::Active as u8);
/// Between entering a state and the wake that leaves it, from wherever that comes.
static SLEEPING: AtomicBool = AtomicBool::new(false);

/// The state the system is in. Threads always see `Active`, as they only run once it's over.
/// Notifiers, and devices' callbacks while being suspended and resumed, see the state itself.
pub fn state() -> SystemState {
    SystemState::from_raw(STATE.load(Relaxed))
}

/// Registers a function to be told about changes of state. Fails with `Busy` if
/// `CONFIG_PM_MAX_NOTIFIERS` are already registered.
pub fn on_change(notifier: Notifier) -> Result<(), PmError> {
    let mut guard = KernelGuard::lock();
    let slot = TABLE.get(&mut guard.token).iter_mut().find(|n| n.is_none());
    match slot {
        Some(slot) => {
            *slot = Some(notifier);
            Ok(())
        }
        None => Err(PmError::Busy),
    }
}

/// Stops telling a function about changes of state.
pub fn remove_on_change(notifier: Notifier) {
    let mut guard = KernelGuard::lock();
    for slot in TABLE.get(&mut guard.token) {
        if slot.is_some_and(|n| core::ptr::fn_addr_eq(n, notifier)) {
            *slot = None;
        }
    }
}

fn notify(state: SystemState, phase: Phase) {
    let table = {
        let mut guard = KernelGuard::lock();
        *TABLE.get(&mut guard.token)
    };
    for notifier in table.into_iter().flatten() {
        notifier(Change { state, phase });
    }
}

fn path_of(index: usize) -> &'static str {
    crate::device::device_at(index).map_or("?", |d| d.path())
}

/// Suspends what can be, last started first. If a device refuses, that's as far as it goes: what
/// it depends on stays awake for it, and the CPU can still rest. What did go comes back on waking.
fn suspend_devices() {
    for device in crate::device::walk_reverse() {
        if let Err(error) = tree::system_suspend(&Devices, device) {
            crate::println!("pm: {} won't suspend: {:?}", path_of(device), error);
            return;
        }
    }
}

fn resume_devices() {
    for device in crate::device::walk_forward() {
        if let Err(error) = tree::system_resume(&Devices, device) {
            crate::println!("pm: {} won't resume: {:?}", path_of(device), error);
        }
    }
}

/// With interrupts masked: goes into a state, as far as anything can stop that.
fn enter(state: SystemState) {
    STATE.store(state as u8, Relaxed);
    SLEEPING.store(true, Relaxed);
    notify(state, Phase::Entering);
    // If a thread is part way through changing a device, it's waiting for something, and that's a
    // bad moment to change devices under it. There's still the CPU to rest.
    if state.suspends_devices() && !in_progress() {
        suspend_devices();
    }
}

/// Leaves the current state, if there is one. Runs from the first interrupt or the idle thread,
/// whichever gets there first, always with interrupts masked. Nothing else runs until this is done.
pub(crate) fn wake() {
    if !SLEEPING.swap(false, Relaxed) {
        return;
    }
    let state = self::state();
    if state.suspends_devices() {
        resume_devices();
    }
    STATE.store(SystemState::Active as u8, Relaxed);
    notify(state, Phase::Exited);
}

/// With interrupts masked and nothing else to run: spends the time until the next interrupt in
/// whatever state the policy says, given when something is next due. Returns awake, still masked.
pub(crate) fn idle(next_due: Option<u64>) {
    let us_until_due = next_due.map(|due| ticks_to_us(due.saturating_sub(SysTimer::now()), TICK_HZ));
    match policy::next_state(us_until_due) {
        SystemState::Active => Cpu::idle_wait(),
        SystemState::SoftOff => turn_off_now(),
        state => {
            enter(state);
            Cpu::idle_wait();
            wake();
        }
    }
}

fn turn_off_now() -> ! {
    enter(SystemState::SoftOff);
    // What the notifiers printed goes out first, as `exit` has it: on sifive_u, QEMU's UART sends its
    // 8 bytes on a timer, and the end of HERMES-TEST-END went with the machine.
    crate::console::drain();
    Cpu::power_off()
}

/// Turns the machine off for good, after telling notifiers and suspending devices. It starts again
/// as a cold boot, if anything starts it. Returns only if `SoftOff` is locked, with `Busy`.
pub fn soft_off() -> Result<core::convert::Infallible, PmError> {
    if policy::is_locked(SystemState::SoftOff) {
        return Err(PmError::Busy);
    }
    // Never undone, as nothing comes after this.
    let _guard = KernelGuard::lock();
    turn_off_now()
}
