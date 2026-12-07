//! Meta-IRQ threads with several CPUs: every CPU busy with a cooperative thread that never gives way, and
//! a meta-IRQ that may only run on another CPU than the one that wakes it. That CPU has to be interrupted,
//! and its cooperative thread preempted, and then given back its CPU. Nothing else would ever get in.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering::SeqCst};
use hermes::smp::{cpu_bit, current_cpu, online_cpus};
use hermes::sync::Semaphore;
use hermes::thread::Thread;
use hermes::time::{Timeout, millis_to_ticks, now};

const CPUS: usize = hermes_config::MP_MAX_NUM_CPUS as usize;
const THREAD_STACK: usize = 8192;

static WAKE: Semaphore = Semaphore::new(0, 1);
static SPINNING: AtomicU32 = AtomicU32::new(0);
static STOP: AtomicBool = AtomicBool::new(false);
static META_RAN_ON: AtomicUsize = AtomicUsize::new(usize::MAX);
/// The meta-IRQ only got in once the cooperative threads had given up waiting for it, and stopped.
static LATE: AtomicBool = AtomicBool::new(false);
/// Each cooperative thread's CPU, as it ended: still the one it was given.
static ENDED_ON: [AtomicUsize; CPUS] = [const { AtomicUsize::new(usize::MAX) }; CPUS];

fn meta() {
    WAKE.take(Timeout::Forever).unwrap();
    LATE.store(STOP.load(SeqCst), SeqCst);
    META_RAN_ON.store(current_cpu(), SeqCst);
}

hermes::thread!(META, stack = THREAD_STACK, priority = 0, meta);

/// Spins on its CPU without ever giving it up, as a cooperative thread may. The one on CPU 0 wakes the
/// meta-IRQ once they're all spinning, and calls a stop once it's run, or after long enough that it
/// never will.
fn spin() {
    let me = current_cpu();
    SPINNING.fetch_add(1, SeqCst);
    while SPINNING.load(SeqCst) < CPUS as u32 {
        core::hint::spin_loop();
    }
    if me == 0 {
        WAKE.give();
        let give_up = now() + millis_to_ticks(5_000);
        while META_RAN_ON.load(SeqCst) == usize::MAX && now() < give_up {
            core::hint::spin_loop();
        }
        STOP.store(true, SeqCst);
    }
    while !STOP.load(SeqCst) {
        core::hint::spin_loop();
    }
    ENDED_ON[me].store(current_cpu(), SeqCst);
}

hermes::thread!(SPIN_0, stack = THREAD_STACK, priority = 3, spin);
hermes::thread!(SPIN_1, stack = THREAD_STACK, priority = 3, spin);
hermes::thread!(SPIN_2, stack = THREAD_STACK, priority = 3, spin);
hermes::thread!(SPIN_3, stack = THREAD_STACK, priority = 3, spin);

static SPINNERS: [&Thread; 4] = [&SPIN_0, &SPIN_1, &SPIN_2, &SPIN_3];

hermes::ktest! {
    // verifies: HRM-SCHED-010
    fn a_meta_irq_takes_a_cpu_every_cpu_of_which_is_cooperative() {
        assert_eq!(online_cpus(), CPUS);
        for target in 1..CPUS {
            SPINNING.store(0, SeqCst);
            STOP.store(false, SeqCst);
            META_RAN_ON.store(usize::MAX, SeqCst);
            LATE.store(false, SeqCst);
            META.set_cpu_mask(cpu_bit(target));
            // More urgent than main, so it's waiting by the time this goes on.
            META.start();
            for (cpu, spinner) in SPINNERS.iter().enumerate().take(CPUS) {
                ENDED_ON[cpu].store(usize::MAX, SeqCst);
                spinner.set_cpu_mask(cpu_bit(cpu));
                spinner.start();
            }
            for spinner in SPINNERS.iter().take(CPUS) {
                spinner.join();
            }
            META.join();
            assert_eq!(META_RAN_ON.load(SeqCst), target, "the meta-IRQ never got a CPU");
            assert!(!LATE.load(SeqCst), "the meta-IRQ only ran once the cooperative threads had stopped");
            for (cpu, ended) in ENDED_ON.iter().enumerate() {
                assert_eq!(ended.load(SeqCst), cpu);
            }
        }
    }
}

hermes::ktest_main!("smp_metairq");
