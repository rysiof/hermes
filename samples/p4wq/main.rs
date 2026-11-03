//! A priority work queue: items of work, each with its own priority and deadline, run on a pool of
//! threads, most urgent first, whatever order they were submitted in.
//!
//! The pool's one thread is kept busy while jobs pile up behind it, and then runs them all: by
//! priority, then by the earliest deadline, then oldest first. Each runs at its own priority.
//!
//!     bazel run //samples/p4wq:p4wq_qemu_riscv64
#![no_std]
#![no_main]

use hermes::p4wq::{P4Error, P4Work};
use hermes::sync::{Semaphore, SpinLock};
use hermes::thread::current_priority;
use hermes::time::{Timeout, millis_to_ticks, now};
use hermes::{ExitCode, println};

/// What there is to do, as names for the console.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Job {
    Motor,
    Sensor,
    Telemetry,
    Display,
    Logs,
    Watchdog,
    Backup,
}

impl Job {
    const fn name(self) -> &'static str {
        match self {
            Job::Motor => "motor control",
            Job::Sensor => "sensor read",
            Job::Telemetry => "telemetry",
            Job::Display => "display refresh",
            Job::Logs => "log rotation",
            Job::Watchdog => "watchdog kick",
            Job::Backup => "backup",
        }
    }
}

const JOBS: usize = 7;

/// The order the jobs ran in, as the worker found them.
static RAN: SpinLock<([Option<Job>; JOBS], usize)> = SpinLock::new(([None; JOBS], 0));

fn run(job: Job) {
    println!("  running {:15} at priority {}", job.name(), current_priority());
    let mut ran = RAN.lock();
    let (order, count) = &mut *ran;
    order[*count] = Some(job);
    *count += 1;
}

static MOTOR: P4Work = P4Work::new(|| run(Job::Motor));
static SENSOR: P4Work = P4Work::new(|| run(Job::Sensor));
static TELEMETRY: P4Work = P4Work::new(|| run(Job::Telemetry));
static DISPLAY: P4Work = P4Work::new(|| run(Job::Display));
static LOGS: P4Work = P4Work::new(|| run(Job::Logs));
static WATCHDOG: P4Work = P4Work::new(|| run(Job::Watchdog));
static BACKUP: P4Work = P4Work::new(|| run(Job::Backup));

/// A job that keeps the pool's thread busy until it's told to stop, so the rest have to queue.
static STARTED: Semaphore = Semaphore::new(0, 1);
static RELEASE: Semaphore = Semaphore::new(0, 1);

fn hold_the_worker() {
    STARTED.give();
    RELEASE.take(Timeout::Forever).unwrap();
}

static HOLD: P4Work = P4Work::new(hold_the_worker);

// One worker, so the order is the queue's alone. With more, an urgent job can start while a long one runs.
hermes::p4wq!(POOL, workers = [WORKER], stack = 4096, queue = 8);

/// The main thread's priority is 16. Lower numbers are more urgent.
const HOLD_PRIORITY: u8 = 1;

fn entry() {
    println!("Hermes p4wq sample: one worker, {} jobs", JOBS);
    POOL.start();
    POOL.submit(&HOLD, HOLD_PRIORITY, None).unwrap();
    STARTED.take(Timeout::Forever).unwrap();
    println!("the worker is busy; submitting:");

    let soon = |ms| Some(now() + millis_to_ticks(ms));
    let jobs: [(&'static P4Work, Job, u8, Option<u64>); JOBS] = [
        (&LOGS, Job::Logs, 14, None),
        (&SENSOR, Job::Sensor, 8, soon(200)),
        (&TELEMETRY, Job::Telemetry, 12, None),
        (&BACKUP, Job::Backup, 15, None),
        (&MOTOR, Job::Motor, 8, soon(50)),
        (&DISPLAY, Job::Display, 12, None),
        (&WATCHDOG, Job::Watchdog, 3, None),
    ];
    for (work, job, priority, deadline) in jobs {
        POOL.submit(work, priority, deadline).unwrap();
        match deadline {
            Some(_) => println!("  {:15} priority {:2}, with a deadline", job.name(), priority),
            None => println!("  {:15} priority {:2}", job.name(), priority),
        }
    }
    // An item is in the queue once at most.
    assert_eq!(POOL.submit(&MOTOR, 8, None), Err(P4Error::Busy));
    println!("motor control again: refused, it's queued already");
    // And can be taken out while it waits.
    assert!(POOL.cancel(&BACKUP));
    println!("backup: cancelled");

    println!("letting the worker go:");
    RELEASE.give();
    for (work, ..) in jobs {
        work.wait(Timeout::Forever).unwrap();
    }

    let (order, count) = *RAN.lock();
    let expected = [
        Job::Watchdog,
        Job::Motor,
        Job::Sensor,
        Job::Telemetry,
        Job::Display,
        Job::Logs,
    ];
    assert_eq!(order[..count], expected.map(Some), "not most urgent first");
    println!("{} jobs ran, most urgent first", count);
    hermes::exit(ExitCode::Success);
}

hermes::main!(entry);
