//! What several CPUs have to decide among themselves, with no hardware in sight: which thread each one
//! should be running, and which of them need telling. See §7.25 of the design.
//!
//! A thread on a CPU stays in the scheduler's structure, as it does with one CPU. So what's best for a
//! CPU is the first in the scheduler's order that it may run and that isn't running elsewhere. Once
//! it's got something, a CPU only gives way to what outranks it. Those two rules are all of it:
//! migration is a thread that lost its CPU being first in another's list.
//!
//! With meta-IRQ threads (`NUM_METAIRQ_PRIORITIES`, [`crate::metairq`]) there are two more: a meta-IRQ
//! takes a CPU from what it outranks even where that can't be preempted, and a thread a meta-IRQ took a
//! CPU from is that CPU's to go back to, which no other CPU takes meanwhile.

use crate::ThreadId;
use crate::metairq::is_metairq;
use crate::sched::Scheduler;
use crate::{Priority, ThreadParams};

#[cfg(test)]
mod tests;

/// A set of CPUs, as bits. Sixteen is the most `MP_MAX_NUM_CPUS` allows.
pub type CpuMask = u16;

/// Every CPU.
pub const ALL_CPUS: CpuMask = CpuMask::MAX;

pub const fn cpu_bit(cpu: usize) -> CpuMask {
    1 << cpu
}

/// What's going on on a CPU, as far as choosing goes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct CpuState {
    /// What it's running, or `None` if it hasn't started on anything yet.
    pub current: Option<ThreadId>,
    /// False if that thread has blocked, ended, or may not run here any more.
    pub runnable: bool,
    /// False for a cooperative thread, and under the scheduler lock.
    pub preemptible: bool,
    /// It has offered the CPU up, to anything at all that's next.
    pub yielding: bool,
    /// It's this CPU's idle thread, which gives way to anything, whatever the scheduler thinks of ranks.
    pub idle: bool,
    /// A thread a meta-IRQ took this CPU from, ready and allowed here, that it goes back to once no meta-IRQ
    /// wants it.
    pub held: Option<ThreadId>,
}

impl CpuState {
    pub const fn new() -> Self {
        Self {
            current: None,
            runnable: false,
            preemptible: true,
            yielding: false,
            idle: false,
            held: None,
        }
    }
}

impl Default for CpuState {
    fn default() -> Self {
        Self::new()
    }
}

/// The thread CPU `me` should move to, or `None` to stay on what it's got. `allowed` says what may
/// run on `me`, and `params` what the scheduler was last told about a thread. Priorities below `metairq`
/// are meta-IRQ threads': 0 for none.
pub fn decide<S: Scheduler>(
    sched: &S,
    cpus: &[CpuState],
    me: usize,
    allowed: impl Fn(ThreadId) -> bool,
    params: impl Fn(ThreadId) -> ThreadParams,
    metairq: Priority,
) -> Option<ThreadId> {
    let state = &cpus[me];
    let keeps = if state.runnable { state.current } else { None };
    // An idle thread is the last resort, wherever a scheduler that ignores priorities has it in line.
    let wanted = if state.idle { None } else { keeps };
    let best = sched.first_where(|id| {
        Some(id) == wanted
            || (Some(id) != keeps
                && allowed(id)
                && !cpus
                    .iter()
                    .enumerate()
                    .any(|(cpu, other)| cpu != me && (other.current == Some(id) || other.held == Some(id))))
    });
    let is_metairq = |id: ThreadId| is_metairq(params(id).priority, metairq);
    // What a meta-IRQ took this CPU from comes before anything but another meta-IRQ.
    let best = match state.held {
        Some(held) if !best.is_some_and(is_metairq) => held,
        _ => best?,
    };
    let Some(current) = keeps else {
        return Some(best);
    };
    if best == current {
        return None;
    }
    if state.idle || state.yielding {
        return Some(best);
    }
    ((state.preemptible || is_metairq(best)) && S::outranks(params(best), params(current))).then_some(best)
}

/// Which CPUs other than `me` should be interrupted to look again: those with something to move to.
/// CPU `cpu` is considered if `online` has it. `allowed` is as for [`decide`], and takes the CPU too.
pub fn cpus_to_kick<S: Scheduler>(
    sched: &S,
    cpus: &[CpuState],
    me: usize,
    online: CpuMask,
    allowed: impl Fn(ThreadId, usize) -> bool,
    params: impl Fn(ThreadId) -> ThreadParams + Copy,
    metairq: Priority,
) -> CpuMask {
    let mut mask = 0;
    for cpu in 0..cpus.len() {
        if cpu != me
            && online & cpu_bit(cpu) != 0
            && decide(sched, cpus, cpu, |id| allowed(id, cpu), params, metairq).is_some()
        {
            mask |= cpu_bit(cpu);
        }
    }
    mask
}

/// How much of its time slice a CPU's thread has left. One clock per CPU, as one for all of them would
/// have each thread's slice paid for by the others.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct SliceClock {
    left: u32,
}

impl SliceClock {
    pub const fn new(ticks: u32) -> Self {
        Self { left: ticks }
    }

    /// The CPU has a new thread, or one that's on its own, which keeps its CPU however long it runs.
    pub fn restart(&mut self, ticks: u32) {
        self.left = ticks;
    }

    /// Charges `elapsed` to the thread. True means its slice has run out. A slice of no ticks never does.
    pub fn charge(&mut self, elapsed: u32, ticks: u32) -> bool {
        if ticks == 0 {
            return false;
        }
        self.left = self.left.saturating_sub(elapsed);
        if self.left == 0 {
            self.left = ticks;
            return true;
        }
        false
    }
}
