//! Choosing compared with a naive model of what should be chosen, under random operations, and the
//! promises that make: after everyone has looked again, nothing outranked is left on a CPU while
//! something better waits.

use super::*;
use crate::Priority;
use crate::sched::{Bitmap, Edf, Fifo};
use crate::testutil::Rng;
use std::vec::Vec;

const THREADS: usize = 12;
const CPUS: usize = 4;
const LEVELS: usize = 8;
const IDLE_LEVEL: Priority = LEVELS as Priority - 1;

/// One thread as the model has it. The idle threads are the first `CPUS`, as in the kernel.
#[derive(Clone, Copy)]
struct Thread {
    ready: bool,
    params: ThreadParams,
    mask: CpuMask,
}

struct Model<S> {
    sched: S,
    threads: [Thread; THREADS],
    cpus: [CpuState; CPUS],
    /// The scheduler's order, the slow way: a list of who's ready, in that order.
    order: Vec<ThreadId>,
    /// Sorted by this, and first come first served after that.
    key: fn(ThreadParams) -> (u8, u64),
    /// Whether anything can take a CPU from something that hasn't given it up.
    preemptive: bool,
    /// Priorities below this are meta-IRQ threads'.
    metairq: Priority,
    /// What each CPU owes a return to, from a meta-IRQ taking it.
    held: [Option<ThreadId>; CPUS],
}

fn is_idle(id: ThreadId) -> bool {
    id.index() < CPUS
}

impl<S: Scheduler> Model<S> {
    fn new(sched: S, key: fn(ThreadParams) -> (u8, u64), preemptive: bool) -> Self {
        Self::with_metairq(sched, key, preemptive, 0)
    }

    fn with_metairq(mut sched: S, key: fn(ThreadParams) -> (u8, u64), preemptive: bool, metairq: Priority) -> Self {
        let mut threads = [Thread {
            ready: false,
            params: ThreadParams::priority(1),
            mask: ALL_CPUS,
        }; THREADS];
        let mut order = Vec::new();
        for (cpu, thread) in threads.iter_mut().enumerate().take(CPUS) {
            *thread = Thread {
                ready: true,
                params: ThreadParams::priority(IDLE_LEVEL),
                mask: cpu_bit(cpu),
            };
            sched.insert(ThreadId(cpu as u16), thread.params);
            order.push(ThreadId(cpu as u16));
        }
        let mut model = Self {
            sched,
            threads,
            cpus: [CpuState::new(); CPUS],
            order,
            key,
            preemptive,
            metairq,
            held: [None; CPUS],
        };
        for cpu in 0..CPUS {
            model.refresh(cpu);
        }
        model.settle();
        model
    }

    fn params(&self) -> impl Fn(ThreadId) -> ThreadParams + Copy + '_ {
        |id| self.threads[id.index()].params
    }

    fn allowed(&self, cpu: usize) -> impl Fn(ThreadId) -> bool + '_ {
        move |id| self.threads[id.index()].mask & cpu_bit(cpu) != 0
    }

    /// Has the CPU's view of its current thread match the facts, as the kernel does when it asks.
    fn refresh(&mut self, cpu: usize) {
        if let Some(id) = self.cpus[cpu].current {
            let thread = &self.threads[id.index()];
            self.cpus[cpu].runnable = thread.ready && thread.mask & cpu_bit(cpu) != 0;
            self.cpus[cpu].idle = is_idle(id);
        }
        // As the kernel says it: only one that can be gone back to here.
        self.cpus[cpu].held = self.held[cpu]
            .filter(|id| self.threads[id.index()].ready && self.threads[id.index()].mask & cpu_bit(cpu) != 0);
    }

    /// Where things are, for a failure to say.
    fn dump(&self) -> std::string::String {
        let threads: Vec<_> = (0..THREADS)
            .map(|i| {
                let t = &self.threads[i];
                (i, t.ready, t.params.priority, t.params.deadline, t.mask)
            })
            .collect();
        std::format!("cpus {:?}\nheld {:?}\nthreads {:?}", self.cpus, self.held, threads)
    }

    fn is_metairq(&self, id: ThreadId) -> bool {
        self.threads[id.index()].params.priority < self.metairq
    }

    /// What should be chosen, from first principles. Only the scheduler's own order comes from it.
    fn naive(&self, cpu: usize) -> Option<ThreadId> {
        let state = &self.cpus[cpu];
        let keeps = if state.runnable { state.current } else { None };
        let mut candidates: Vec<ThreadId> = self
            .order
            .iter()
            .copied()
            .filter(|id| {
                if Some(*id) == keeps {
                    return !state.idle;
                }
                let elsewhere = (0..CPUS).any(|other| {
                    other != cpu && (self.cpus[other].current == Some(*id) || self.cpus[other].held == Some(*id))
                });
                !elsewhere && self.threads[id.index()].mask & cpu_bit(cpu) != 0
            })
            .collect();
        candidates.sort_by_key(|id| (self.key)(self.threads[id.index()].params));
        // On an idle CPU that's only what the scheduler says if it isn't what it's already on.
        let best = match (candidates.first(), state.held) {
            (Some(&best), _) if self.is_metairq(best) => best,
            (_, Some(held)) => held,
            (best, None) => *best?,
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
        let outranks = self.preemptive
            && (self.key)(self.threads[best.index()].params) < (self.key)(self.threads[current.index()].params);
        ((state.preemptible || self.is_metairq(best)) && outranks).then_some(best)
    }

    fn decide(&self, cpu: usize) -> Option<ThreadId> {
        decide(
            &self.sched,
            &self.cpus,
            cpu,
            self.allowed(cpu),
            self.params(),
            self.metairq,
        )
    }

    /// What a CPU owes after it moves from what it had to `next`, as Zephyr's `update_metairq_preempt`
    /// has it: a meta-IRQ coming in owes a return to a thread that was still ready and couldn't otherwise
    /// have lost the CPU, and anything else coming in settles it.
    fn note_move(&mut self, cpu: usize, next: ThreadId) {
        // Wherever it's run, it's been gone back to.
        for held in &mut self.held {
            if *held == Some(next) {
                *held = None;
            }
        }
        if !self.is_metairq(next) {
            self.held[cpu] = None;
            return;
        }
        let state = self.cpus[cpu];
        if let Some(from) = state.current
            && state.runnable
            && !state.preemptible
            && !self.is_metairq(from)
        {
            self.held[cpu] = Some(from);
        }
    }

    /// Everyone looks again until nobody wants to move, as interrupts between CPUs make them do. It
    /// must stop, or CPUs would pass threads around for ever, and do so quickly.
    fn settle(&mut self) {
        for _ in 0..(THREADS * CPUS * 4) {
            let mut moved = false;
            for cpu in 0..CPUS {
                // The kernel works out every CPU's state afresh each time it chooses.
                for each in 0..CPUS {
                    self.refresh(each);
                }
                let choice = self.decide(cpu);
                assert_eq!(choice, self.naive(cpu), "cpu {} in {:?}", cpu, self.cpus);
                self.cpus[cpu].yielding = false;
                if let Some(next) = choice {
                    self.note_move(cpu, next);
                    self.cpus[cpu].current = Some(next);
                    self.refresh(cpu);
                    moved = true;
                }
            }
            if !moved {
                self.check();
                return;
            }
        }
        panic!("CPUs never settled: {:?}", self.cpus);
    }

    fn check(&self) {
        // Nobody's left wanting, which is what an interrupt to it would have been about.
        let params = self.params();
        let kick = cpus_to_kick(
            &self.sched,
            &self.cpus,
            0,
            ALL_CPUS,
            |id, cpu| self.threads[id.index()].mask & cpu_bit(cpu) != 0,
            params,
            self.metairq,
        );
        assert_eq!(kick, 0, "{}", self.dump());
        for (cpu, state) in self.cpus.iter().enumerate() {
            let current = state
                .current
                .expect("a CPU with nothing, when idle threads are always ready");
            let thread = &self.threads[current.index()];
            assert!(thread.ready, "cpu {} is on a thread that isn't ready", cpu);
            assert!(thread.mask & cpu_bit(cpu) != 0, "thread {:?} is off its CPUs", current);
            for other in cpu + 1..CPUS {
                assert_ne!(self.cpus[other].current, state.current, "one thread on two CPUs");
            }
        }
        // The promise: whatever's waiting doesn't outrank what's running anywhere it may run,
        // unless that was told not to give way. An idle CPU in its mask means it isn't waiting at all.
        for &id in &self.order {
            // A thread owed a return waits for its CPU, by the rules.
            if self
                .cpus
                .iter()
                .any(|state| state.current == Some(id) || state.held == Some(id))
            {
                continue;
            }
            for (cpu, state) in self.cpus.iter().enumerate() {
                if self.threads[id.index()].mask & cpu_bit(cpu) == 0 {
                    continue;
                }
                let current = state.current.unwrap();
                assert!(!is_idle(current), "{:?} is waiting while cpu {} is idle", id, cpu);
                // A CPU that owes a return goes back to that first, unless a meta-IRQ wants it.
                if state.held.is_some() && !self.is_metairq(id) {
                    continue;
                }
                // A meta-IRQ waits for nothing it outranks, preemptible or not.
                if self.preemptive && (state.preemptible || self.is_metairq(id)) {
                    let (waiting, running) = (
                        (self.key)(self.threads[id.index()].params),
                        (self.key)(self.threads[current.index()].params),
                    );
                    assert!(
                        waiting >= running,
                        "{:?} waits behind {:?} on cpu {}: {}",
                        id,
                        current,
                        cpu,
                        self.dump()
                    );
                }
            }
        }
    }

    fn make_ready(&mut self, id: ThreadId) {
        let thread = &mut self.threads[id.index()];
        thread.ready = true;
        let params = thread.params;
        self.sched.insert(id, params);
        self.order.push(id);
    }

    fn make_not_ready(&mut self, id: ThreadId) {
        // Suspended or ended, it's owed nothing: the kernel forgets it.
        for held in &mut self.held {
            if *held == Some(id) {
                *held = None;
            }
        }
        self.threads[id.index()].ready = false;
        self.sched.remove(id);
        self.order.retain(|other| *other != id);
    }

    fn step(&mut self, rng: &mut Rng) {
        let id = ThreadId(rng.below(THREADS as u64) as u16);
        let cpu = rng.below(CPUS as u64) as usize;
        let user = !is_idle(id);
        match rng.below(8) {
            0 | 1 if user && !self.threads[id.index()].ready => {
                self.threads[id.index()].params = ThreadParams {
                    priority: rng.below(LEVELS as u64 - 1) as Priority,
                    deadline: (rng.below(2) == 0).then(|| rng.below(4)),
                };
                self.make_ready(id);
            }
            // Blocking and being aborted are the same to the choosing, wherever it's running.
            2 if user && self.threads[id.index()].ready => self.make_not_ready(id),
            3 => {
                if let Some(current) = self.cpus[cpu].current {
                    self.sched.rotate(current);
                    self.order.retain(|other| *other != current);
                    self.order.push(current);
                    self.cpus[cpu].yielding = true;
                }
            }
            4 if user && self.threads[id.index()].ready => {
                let params = ThreadParams {
                    priority: rng.below(LEVELS as u64 - 1) as Priority,
                    deadline: self.threads[id.index()].params.deadline,
                };
                self.threads[id.index()].params = params;
                self.sched.update(id, params);
                // A scheduler that ignores priorities leaves it where it is.
                if self.preemptive {
                    self.order.retain(|other| *other != id);
                    self.order.push(id);
                }
            }
            5 if user => {
                // Never empty: the kernel refuses that.
                self.threads[id.index()].mask = rng.below(ALL_CPUS as u64) as CpuMask | 1;
                self.threads[id.index()].mask &= (1 << CPUS) - 1;
            }
            6 => self.cpus[cpu].preemptible = !self.cpus[cpu].preemptible,
            _ => {}
        }
        self.settle();
    }
}

fn bitmap_key(params: ThreadParams) -> (u8, u64) {
    (params.priority, 0)
}

fn edf_key(params: ThreadParams) -> (u8, u64) {
    (params.priority, params.deadline.unwrap_or(u64::MAX))
}

fn fifo_key(_params: ThreadParams) -> (u8, u64) {
    (0, 0)
}

const SEEDS: u64 = 40;
const STEPS: usize = 1500;

#[test]
fn bitmap_chooses_as_the_model_does() {
    for seed in 1..=SEEDS {
        let mut rng = Rng::new(seed);
        let mut model = Model::new(Bitmap::<THREADS, LEVELS>::new(10), bitmap_key, true);
        for _ in 0..STEPS {
            model.step(&mut rng);
        }
    }
}

// verifies: HRM-SCHED-010
#[test]
fn bitmap_with_meta_irqs_chooses_as_the_model_does() {
    for seed in 1..=SEEDS {
        let mut rng = Rng::new(seed);
        let mut model = Model::with_metairq(Bitmap::<THREADS, LEVELS>::new(10), bitmap_key, true, 2);
        for _ in 0..STEPS {
            model.step(&mut rng);
        }
    }
}

// verifies: HRM-SCHED-010
#[test]
fn edf_with_meta_irqs_chooses_as_the_model_does() {
    for seed in 1..=SEEDS {
        let mut rng = Rng::new(seed);
        let mut model = Model::with_metairq(Edf::<THREADS>::new(), edf_key, true, 3);
        for _ in 0..STEPS {
            model.step(&mut rng);
        }
    }
}

#[test]
fn edf_chooses_as_the_model_does() {
    for seed in 1..=SEEDS {
        let mut rng = Rng::new(seed);
        let mut model = Model::new(Edf::<THREADS>::new(), edf_key, true);
        for _ in 0..STEPS {
            model.step(&mut rng);
        }
    }
}

#[test]
fn fifo_chooses_as_the_model_does() {
    for seed in 1..=SEEDS {
        let mut rng = Rng::new(seed);
        let mut model = Model::new(Fifo::<THREADS>::new(), fifo_key, false);
        for _ in 0..STEPS {
            model.step(&mut rng);
        }
    }
}

// Each rule by itself, so that a failure says which one.

fn t(i: u16) -> ThreadId {
    ThreadId(i)
}

fn running(id: u16) -> CpuState {
    CpuState {
        current: Some(t(id)),
        runnable: true,
        preemptible: true,
        yielding: false,
        idle: false,
        held: None,
    }
}

fn level(priority: Priority) -> ThreadParams {
    ThreadParams::priority(priority)
}

type Sched = Bitmap<8, 8>;

fn scheduler(threads: &[(u16, Priority)]) -> Sched {
    let mut sched = Sched::new(0);
    for (id, priority) in threads {
        sched.insert(t(*id), level(*priority));
    }
    sched
}

fn by_id(threads: &'static [(u16, Priority)]) -> impl Fn(ThreadId) -> ThreadParams + Copy {
    move |id| level(threads.iter().find(|(other, _)| *other == id.0).unwrap().1)
}

#[test]
fn something_better_takes_the_cpu() {
    const THREADS: &[(u16, Priority)] = &[(0, 5), (1, 3)];
    let sched = scheduler(THREADS);
    let cpus = [running(0)];
    assert_eq!(decide(&sched, &cpus, 0, |_| true, by_id(THREADS), 0), Some(t(1)));
}

#[test]
fn an_equal_doesnt() {
    const THREADS: &[(u16, Priority)] = &[(0, 5), (1, 5)];
    let mut sched = scheduler(THREADS);
    let cpus = [running(1)];
    // Thread 0 is ahead of it in the queue, and that's still not a reason.
    assert_eq!(sched.peek(), Some(t(0)));
    assert_eq!(decide(&sched, &cpus, 0, |_| true, by_id(THREADS), 0), None);
    // Unless it offered.
    let cpus = [CpuState {
        yielding: true,
        ..running(1)
    }];
    assert_eq!(decide(&sched, &cpus, 0, |_| true, by_id(THREADS), 0), Some(t(0)));
    sched.rotate(t(0));
    assert_eq!(decide(&sched, &cpus, 0, |_| true, by_id(THREADS), 0), None);
}

#[test]
fn a_thread_on_another_cpu_isnt_chosen_however_good() {
    const THREADS: &[(u16, Priority)] = &[(0, 1), (1, 2), (2, 7)];
    let sched = scheduler(THREADS);
    let cpus = [running(0), running(2)];
    assert_eq!(decide(&sched, &cpus, 1, |_| true, by_id(THREADS), 0), Some(t(1)));
    let cpus = [running(0), running(1)];
    assert_eq!(decide(&sched, &cpus, 1, |_| true, by_id(THREADS), 0), None);
}

#[test]
fn a_mask_is_obeyed_even_for_something_better() {
    const THREADS: &[(u16, Priority)] = &[(0, 1), (1, 5)];
    let sched = scheduler(THREADS);
    let cpus = [running(1)];
    assert_eq!(decide(&sched, &cpus, 0, |id| id != t(0), by_id(THREADS), 0), None);
}

#[test]
fn a_thread_leaves_a_cpu_it_may_no_longer_be_on() {
    const THREADS: &[(u16, Priority)] = &[(0, 1), (1, 5)];
    let sched = scheduler(THREADS);
    let cpus = [CpuState {
        runnable: false,
        preemptible: false,
        ..running(0)
    }];
    assert_eq!(decide(&sched, &cpus, 0, |id| id != t(0), by_id(THREADS), 0), Some(t(1)));
}

#[test]
fn nothing_takes_the_cpu_from_what_cant_be_preempted() {
    const THREADS: &[(u16, Priority)] = &[(0, 5), (1, 1)];
    let sched = scheduler(THREADS);
    let cpus = [CpuState {
        preemptible: false,
        ..running(0)
    }];
    assert_eq!(decide(&sched, &cpus, 0, |_| true, by_id(THREADS), 0), None);
}

#[test]
fn an_idle_cpu_takes_anything_even_where_nothing_preempts() {
    let mut sched = Fifo::<4>::new();
    sched.insert(t(0), level(7));
    sched.insert(t(1), level(1));
    let idle = [CpuState {
        idle: true,
        ..running(0)
    }];
    let params = |_| level(1);
    // Though it's first in line.
    assert_eq!(decide(&sched, &idle, 0, |_| true, params, 0), Some(t(1)));
    sched.rotate(t(0));
    assert_eq!(decide(&sched, &idle, 0, |_| true, params, 0), Some(t(1)));
    // A thread isn't preempted there, though it's behind in line.
    let cpus = [running(0)];
    assert_eq!(decide(&sched, &cpus, 0, |_| true, params, 0), None);
    // And with nothing else to do it stays.
    sched.remove(t(1));
    assert_eq!(decide(&sched, &idle, 0, |_| true, params, 0), None);
}

#[test]
fn a_cpu_starting_takes_the_best() {
    const THREADS: &[(u16, Priority)] = &[(0, 5), (1, 3)];
    let sched = scheduler(THREADS);
    assert_eq!(
        decide(&sched, &[CpuState::new()], 0, |_| true, by_id(THREADS), 0),
        Some(t(1))
    );
}

#[test]
fn only_cpus_that_would_move_are_kicked() {
    const THREADS: &[(u16, Priority)] = &[(0, 3), (1, 5), (2, 1), (3, 1)];
    let sched = scheduler(THREADS);
    let cpus = [running(2), running(0), running(1), running(3)];
    let all_allowed = |_, _| true;
    // Nothing's waiting.
    assert_eq!(
        cpus_to_kick(&sched, &cpus, 0, ALL_CPUS, all_allowed, by_id(THREADS), 0),
        0
    );

    let mut sched = sched;
    sched.insert(t(4), level(2));
    let by = |id: ThreadId| level(if id == t(4) { 2 } else { by_id(THREADS)(id).priority });
    // Better than what's on CPUs 1 and 2, but not on 0 and 3.
    assert_eq!(cpus_to_kick(&sched, &cpus, 3, ALL_CPUS, all_allowed, by, 0), 0b0110);
    // It's not for the caller to interrupt itself.
    assert_eq!(cpus_to_kick(&sched, &cpus, 1, ALL_CPUS, all_allowed, by, 0), 0b0100);
    // Or those not up yet.
    assert_eq!(cpus_to_kick(&sched, &cpus, 3, 0b1001, all_allowed, by, 0), 0);
    // Or those it may not run on.
    assert_eq!(
        cpus_to_kick(&sched, &cpus, 3, ALL_CPUS, |id, cpu| id != t(4) || cpu != 1, by, 0),
        0b0100
    );
}

#[test]
fn a_slice_runs_out_and_starts_again() {
    let mut clock = SliceClock::new(10);
    assert!(!clock.charge(4, 10));
    assert!(!clock.charge(5, 10));
    assert!(clock.charge(1, 10));
    assert!(!clock.charge(9, 10));
    clock.restart(10);
    assert!(!clock.charge(9, 10));
    assert!(clock.charge(100, 10));
}

#[test]
fn no_slices_means_no_expiry() {
    let mut clock = SliceClock::new(0);
    assert!(!clock.charge(u32::MAX, 0));
}

// verifies: HRM-SCHED-010
#[test]
fn a_meta_irq_takes_the_cpu_from_what_cant_be_preempted() {
    const THREADS: &[(u16, Priority)] = &[(0, 3), (1, 0), (2, 1)];
    let sched = scheduler(THREADS);
    let cpus = [CpuState {
        preemptible: false,
        ..running(0)
    }];
    assert_eq!(decide(&sched, &cpus, 0, |_| true, by_id(THREADS), 0), None);
    assert_eq!(decide(&sched, &cpus, 0, |_| true, by_id(THREADS), 1), Some(t(1)));
    // Not an equal, or one it outranks.
    let cpus = [CpuState {
        preemptible: false,
        ..running(1)
    }];
    assert_eq!(decide(&sched, &cpus, 0, |_| true, by_id(THREADS), 2), None);
    // And one more urgent takes it from a less urgent one.
    let cpus = [CpuState {
        preemptible: false,
        ..running(2)
    }];
    assert_eq!(decide(&sched, &cpus, 0, |_| true, by_id(THREADS), 2), Some(t(1)));
}

// verifies: HRM-SCHED-010
#[test]
fn a_cpu_goes_back_to_what_a_meta_irq_took_it_from() {
    const THREADS: &[(u16, Priority)] = &[(0, 4), (1, 0), (2, 2), (3, 6)];
    let sched = scheduler(&THREADS[1..]);
    // The meta-IRQ, thread 1, has finished: thread 0 is owed the CPU, though 2 is better.
    let mut sched = sched;
    sched.remove(t(1));
    sched.insert(t(0), level(4));
    let cpus = [
        CpuState {
            runnable: false,
            held: Some(t(0)),
            ..running(1)
        },
        running(3),
    ];
    assert_eq!(decide(&sched, &cpus, 0, |_| true, by_id(THREADS), 1), Some(t(0)));
    // No other CPU takes it meanwhile, however much better than what it has.
    assert_eq!(decide(&sched, &cpus, 1, |_| true, by_id(THREADS), 1), Some(t(2)));
    let cpus = [cpus[0], running(2)];
    assert_eq!(decide(&sched, &cpus, 1, |_| true, by_id(THREADS), 1), None);
    // While a meta-IRQ still wants the CPU, that comes first.
    sched.insert(t(1), level(0));
    assert_eq!(decide(&sched, &cpus, 0, |_| true, by_id(THREADS), 1), Some(t(1)));
}
