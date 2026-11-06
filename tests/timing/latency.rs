//! How long things take to happen, measured on the system timer's counter: an interrupt to its handler,
//! an interrupt to the thread it wakes, a timer's deadline to the thread asleep until it, and how evenly
//! a periodic timer comes round. Each prints its least, middle and most, in nanoseconds.
//!
//! QEMU isn't cycle-accurate, and without `-icount` its time is the host's, which a busy host stalls,
//! so the gates are on the middle of many measurements, and far above what's measured: they're there
//! to catch something broken, such as an interrupt that waits for the next tick, not to say how fast.
//! What's strict is what's never allowed: waking before the deadline.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering::SeqCst};
use hermes::sync::{Semaphore, Timer};
use hermes::time::{self, Timeout};
use hermes::{irq, println, thread};

const SAMPLES: usize = if hermes_config::SMALL_RAM { 16 } else { 64 };
const THREAD_STACK: usize = if hermes_config::SMALL_RAM { 768 } else { 2048 };
/// The gate on the middle of each, in microseconds. A tick is a millisecond.
const MEDIAN_GATE_US: u64 = 2_000;

/// When each sample happened, as counts of the timer plus one, so that zero is not yet. Kept in two
/// words, the high one last, so that every board can store them atomically.
struct Stamps([AtomicU32; SAMPLES], [AtomicU32; SAMPLES]);

impl Stamps {
    const fn new() -> Self {
        Self(
            [const { AtomicU32::new(0) }; SAMPLES],
            [const { AtomicU32::new(0) }; SAMPLES],
        )
    }

    fn set(&self, index: usize, cycles: u64) {
        let stamp = cycles + 1;
        self.0[index].store(stamp as u32, SeqCst);
        self.1[index].store((stamp >> 32) as u32, SeqCst);
    }

    fn raw(&self, index: usize) -> u64 {
        u64::from(self.1[index].load(SeqCst)) << 32 | u64::from(self.0[index].load(SeqCst))
    }

    fn get(&self, index: usize) -> u64 {
        self.raw(index) - 1
    }

    fn clear(&self) {
        for (low, high) in self.0.iter().zip(&self.1) {
            low.store(0, SeqCst);
            high.store(0, SeqCst);
        }
    }
}

static HANDLED: Stamps = Stamps::new();
static WOKEN: Stamps = Stamps::new();
static INDEX: AtomicUsize = AtomicUsize::new(0);

/// Sorts, prints and returns the middle, in nanoseconds.
fn report(what: &str, cycles: &mut [u64]) -> u64 {
    cycles.sort_unstable();
    let ns = |c: u64| time::cycles_to_nanos(c);
    let median = ns(cycles[cycles.len() / 2]);
    println!(
        "latency: {what}: min {} ns, median {} ns, max {} ns, {} samples, a count is {} ns",
        ns(cycles[0]),
        median,
        ns(cycles[cycles.len() - 1]),
        cycles.len(),
        1_000_000_000u64.div_ceil(time::cycles_per_sec().max(1)),
    );
    median
}

fn on_soft() {
    HANDLED.set(INDEX.load(SeqCst), time::cycles());
}

static WAKE: Semaphore = Semaphore::new(0, 1);

fn on_soft_wakes() {
    HANDLED.set(INDEX.load(SeqCst), time::cycles());
    WAKE.give();
}

static WAITER_DONE: AtomicBool = AtomicBool::new(false);

fn waiter() {
    for i in 0..SAMPLES {
        WAKE.take(Timeout::Forever).unwrap();
        WOKEN.set(i, time::cycles());
    }
    WAITER_DONE.store(true, SeqCst);
}

hermes::thread!(WAITER, stack = THREAD_STACK, priority = 2, waiter);

/// Sits in a raise until the handler has run, wherever the port takes the interrupt.
fn wait_for(stamps: &Stamps, index: usize) {
    let deadline = time::now() + time::millis_to_ticks(5000);
    while stamps.raw(index) == 0 {
        assert!(time::now() < deadline, "the interrupt never came");
    }
}

static PERIODIC: Timer = Timer::new(Some(on_period));
static PERIODS: AtomicUsize = AtomicUsize::new(0);

fn on_period() {
    let index = PERIODS.load(SeqCst);
    if index < SAMPLES {
        HANDLED.set(index, time::cycles());
        PERIODS.store(index + 1, SeqCst);
    }
}

fn clear() {
    HANDLED.clear();
    WOKEN.clear();
}

hermes::ktest! {
    // verifies: HRM-TIME-006
    fn an_interrupt_reaches_its_handler() {
        clear();
        irq::connect(irq::SOFT_LINE, 1, on_soft).unwrap();
        let mut cycles = [0; SAMPLES];
        for (i, sample) in cycles.iter_mut().enumerate() {
            INDEX.store(i, SeqCst);
            let raised = time::cycles();
            irq::raise_soft();
            wait_for(&HANDLED, i);
            *sample = HANDLED.get(i) - raised;
        }
        irq::disconnect(irq::SOFT_LINE);
        let median = report("interrupt to handler", &mut cycles);
        assert!(median <= MEDIAN_GATE_US * 1000, "{median} ns");
    }

    // verifies: HRM-TIME-006
    fn an_interrupt_reaches_the_thread_it_wakes() {
        clear();
        WAITER_DONE.store(false, SeqCst);
        irq::connect(irq::SOFT_LINE, 1, on_soft_wakes).unwrap();
        WAITER.start();
        let mut cycles = [0; SAMPLES];
        for (i, sample) in cycles.iter_mut().enumerate() {
            INDEX.store(i, SeqCst);
            let raised = time::cycles();
            irq::raise_soft();
            // The waiter outranks this thread, so it has run by the time this one does again.
            wait_for(&WOKEN, i);
            *sample = WOKEN.get(i) - raised;
            assert!(WOKEN.get(i) >= HANDLED.get(i));
        }
        irq::disconnect(irq::SOFT_LINE);
        WAITER.join();
        assert!(WAITER_DONE.load(SeqCst));
        let median = report("interrupt to thread", &mut cycles);
        assert!(median <= MEDIAN_GATE_US * 1000, "{median} ns");
    }

    // verifies: HRM-TIME-006
    fn a_thread_wakes_after_its_deadline_and_not_long_after() {
        let mut cycles = [0; SAMPLES];
        let mut tick = time::now() + 2;
        for sample in cycles.iter_mut() {
            thread::sleep_until(tick);
            let woke = time::cycles();
            let due = time::cycles_at_tick(tick);
            assert!(woke >= due, "woke at {woke}, before the tick at {due}");
            *sample = woke - due;
            tick += 3;
        }
        let median = report("deadline to thread", &mut cycles);
        assert!(median <= MEDIAN_GATE_US * 1000, "{median} ns");
    }

    // verifies: HRM-TIME-006
    fn a_periodic_timer_comes_round_evenly() {
        clear();
        PERIODS.store(0, SeqCst);
        let period = time::millis_to_ticks(2).max(2);
        PERIODIC.start_ticks(period, period).unwrap();
        let deadline = time::now() + period * (SAMPLES as u64 + 20) * 2;
        while PERIODS.load(SeqCst) < SAMPLES {
            assert!(time::now() < deadline, "only {} periods", PERIODS.load(SeqCst));
            thread::sleep(1);
        }
        PERIODIC.stop();
        let expected = time::cycles_at_tick(period) - time::cycles_at_tick(0);
        // How far each interval is from the period, in counts: the jitter.
        let mut cycles = [0; SAMPLES - 1];
        for (i, sample) in cycles.iter_mut().enumerate() {
            *sample = (HANDLED.get(i + 1) - HANDLED.get(i)).abs_diff(expected);
        }
        let median = report("periodic timer jitter", &mut cycles);
        assert!(median <= MEDIAN_GATE_US * 1000, "{median} ns");
        // Kept to its deadlines, so it doesn't drift: each is as far from where the periods alone put it
        // as the others are. A drift grows with every period, so the second half's median is that far
        // from the first's. Medians, as a host that holds QEMU up makes one late by itself, the first
        // too, which the others would all be measured from otherwise.
        let mut offsets = [0i64; SAMPLES];
        for (i, offset) in offsets.iter_mut().enumerate() {
            *offset = (HANDLED.get(i) - HANDLED.get(0)) as i64 - (expected * i as u64) as i64;
        }
        let median = |half: &mut [i64]| {
            half.sort_unstable();
            half[half.len() / 2]
        };
        let (first, second) = offsets.split_at_mut(SAMPLES / 2);
        let drift = median(second).abs_diff(median(first));
        assert!(time::cycles_to_micros(drift) <= MEDIAN_GATE_US * 4, "drifted {} us", time::cycles_to_micros(drift));
    }
}

hermes::ktest_main!("latency");
