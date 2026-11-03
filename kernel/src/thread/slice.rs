//! Time slices that aren't all the same, for threads sharing a priority: `CONFIG_TIMESLICE_PRIORITY`
//! alone exempts the urgent ones, and with `CONFIG_TIMESLICE_PER_THREAD` a thread or a level can have
//! its own length, and a thread a function to call as its slice ends.
//!
//! `sched::Bitmap` still does the counting, and it's told what to count at each switch. So a change
//! here is seen from the thread's next time on the CPU, and a thread inheriting a priority keeps
//! what it had until then.

use super::*;
use hermes_kcore::sched::slice::SlicePolicy;

pub(super) struct Slices {
    policy: SlicePolicy<THREADS, LEVELS>,
    #[cfg(CONFIG_TIMESLICE_PER_THREAD)]
    callbacks: [Option<fn(ThreadId)>; THREADS],
    #[cfg(CONFIG_TIMESLICE_PER_THREAD)]
    expired: Option<ThreadId>,
}

impl Slices {
    pub(super) const fn new() -> Self {
        Self {
            policy: SlicePolicy::new(
                hermes_config::TIMESLICE_TICKS,
                hermes_config::TIMESLICE_PRIORITY as Priority,
            ),
            #[cfg(CONFIG_TIMESLICE_PER_THREAD)]
            callbacks: [None; THREADS],
            #[cfg(CONFIG_TIMESLICE_PER_THREAD)]
            expired: None,
        }
    }

    #[cfg(CONFIG_TIMESLICE_PER_THREAD)]
    pub(super) fn note_expired(&mut self, id: ThreadId) {
        if self.callbacks[id.index()].is_some() {
            self.expired = Some(id);
        }
    }

    #[cfg(CONFIG_TIMESLICE_PER_THREAD)]
    pub(super) fn forget_thread(&mut self, id: ThreadId) {
        self.policy.forget_thread(id);
        self.callbacks[id.index()] = None;
    }
}

impl Kernel {
    /// A thread's going on the CPU: this is how long it gets. The alarm that's set could be for later
    /// than that, as it was set for another thread's slice.
    pub(super) fn choose_slice(&mut self, next: ThreadId) {
        let priority = self.slots[next.index()].params.priority;
        let ticks = self.slices.policy.ticks_for(next, priority);
        self.sched.set_next_slice(ticks);
        if ticks > 0 && SysTimer::now().saturating_add(u64::from(ticks)) < self.alarm {
            self.program_alarm();
        }
    }
}

/// Runs the function of a thread whose slice just ended, with interrupts masked, in the timer's
/// interrupt, and no borrow of the kernel held, so it can do what a handler can.
#[cfg(CONFIG_TIMESLICE_PER_THREAD)]
pub(super) fn run_expired(guard: &mut KernelGuard) {
    let slices = &mut kernel(guard).slices;
    if let Some(id) = slices.expired.take()
        && let Some(callback) = slices.callbacks[id.index()]
    {
        callback(id);
    }
}

/// Sets a thread's slice, 0 being never sliced, and a function to call each time it ends. `None` for
/// the ticks goes back to what its priority gets.
#[cfg(CONFIG_TIMESLICE_PER_THREAD)]
pub fn set_for_thread(id: ThreadId, ticks: Option<u32>, on_expiry: Option<fn(ThreadId)>) {
    let mut guard = KernelGuard::lock();
    let slices = &mut kernel(&mut guard).slices;
    slices.policy.set_thread(id, ticks);
    slices.callbacks[id.index()] = on_expiry;
}

/// Sets the slice of all threads at a priority without one of their own, 0 being never sliced. `None`
/// goes back to the default.
#[cfg(CONFIG_TIMESLICE_PER_THREAD)]
pub fn set_for_priority(priority: Priority, ticks: Option<u32>) {
    let mut guard = KernelGuard::lock();
    kernel(&mut guard).slices.policy.set_level(priority, ticks);
}

/// Sets the slice of everyone else, and which is the most urgent priority it applies to:
/// `k_sched_time_slice_set`.
#[cfg(CONFIG_TIMESLICE_PER_THREAD)]
pub fn set_default(ticks: u32, ceiling: Priority) {
    let mut guard = KernelGuard::lock();
    kernel(&mut guard).slices.policy.set_default(ticks, ceiling);
}
