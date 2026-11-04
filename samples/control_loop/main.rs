//! A control loop that runs every 500 microseconds, and how evenly it does.
//!
//! The image ticks 100,000 times a second, ten microseconds a tick, which costs nothing while
//! nothing's due, as the kernel is tickless. A thread at a high priority sleeps until each deadline in
//! turn, by when rather than how long, so that it never drifts, reads a simulated motor's speed, runs a
//! PI controller and drives the motor, with a short busy wait standing in for the actuator settling.
//! A thread at a low priority keeps the CPU busy meanwhile, and is preempted at each deadline.
//!
//! Each wake-up is timed on the system timer's own counter against the deadline it was for, and
//! the sample prints how late they were and how far each period was from 500 microseconds. On QEMU
//! these say more about the host than the code: QEMU isn't cycle-accurate, and its time is the host's.
//!
//!     bazel run //samples/control_loop:control_loop_qemu_cortex_m3
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicBool, AtomicU32, Ordering::SeqCst};
use hermes::thread::sleep_until;
use hermes::time;
use hermes::{ExitCode, println};

const PERIOD_US: u64 = 500;
const ITERATIONS: u32 = 400;
const THREAD_STACK: usize = if hermes_config::SMALL_RAM { 1024 } else { 2048 };

/// The motor, as a first-order lag of 20 ms, in thousandths of its top speed.
struct Motor {
    speed: i32,
}

impl Motor {
    /// A step of one period: it moves a fortieth of the way to what it's driven at.
    fn step(&mut self, drive: i32) {
        self.speed += (drive - self.speed) / 40;
    }
}

/// Proportional and integral, in whole numbers, as a small controller would be.
struct Controller {
    setpoint: i32,
    integral: i32,
}

impl Controller {
    fn drive(&mut self, speed: i32) -> i32 {
        let error = self.setpoint - speed;
        self.integral += error;
        (error * 4 + self.integral / 8).clamp(-10_000, 10_000)
    }
}

/// Lateness and jitter, a microsecond a bucket, with the last for anything later.
struct Histogram {
    buckets: [u16; 64],
    max: u64,
}

impl Histogram {
    const fn new() -> Self {
        Self {
            buckets: [0; 64],
            max: 0,
        }
    }

    fn add(&mut self, us: u64) {
        self.buckets[(us as usize).min(63)] += 1;
        self.max = self.max.max(us);
    }

    fn min(&self) -> usize {
        self.buckets.iter().position(|&n| n > 0).unwrap_or(0)
    }

    fn median(&self) -> usize {
        let total: u32 = self.buckets.iter().map(|&n| u32::from(n)).sum();
        let mut seen = 0;
        for (us, &n) in self.buckets.iter().enumerate() {
            seen += u32::from(n);
            if seen * 2 >= total {
                return us;
            }
        }
        63
    }
}

static DONE: AtomicBool = AtomicBool::new(false);
static BACKGROUND_ROUNDS: AtomicU32 = AtomicU32::new(0);

fn control() {
    let period = time::micros_to_ticks(PERIOD_US);
    let mut motor = Motor { speed: 0 };
    let mut controller = Controller {
        setpoint: 1000,
        integral: 0,
    };
    let mut peak = 0;
    let mut lateness = Histogram::new();
    let mut jitter = Histogram::new();
    let mut missed = 0;
    let mut previous: Option<u64> = None;
    let period_cycles = time::cycles_at_tick(period) - time::cycles_at_tick(0);
    let mut deadline = time::now() + period;
    for _ in 0..ITERATIONS {
        sleep_until(deadline);
        let woke = time::cycles();
        let due = time::cycles_at_tick(deadline);
        lateness.add(time::cycles_to_micros(woke - due));
        if let Some(previous) = previous {
            jitter.add(time::cycles_to_micros((woke - previous).abs_diff(period_cycles)));
        }
        previous = Some(woke);

        let drive = controller.drive(motor.speed);
        // The actuator takes a moment to take it up, which a real loop would spend waiting.
        time::busy_wait_us(20);
        motor.step(drive);
        peak = peak.max(motor.speed);

        deadline += period;
        // Already late for the next: it runs at once, and the loop catches up from its deadlines.
        if time::now() >= deadline {
            missed += 1;
        }
    }
    DONE.store(true, SeqCst);
    let error = (motor.speed - controller.setpoint).abs();
    println!(
        "speed {} of {}, error {} per mille, peak {}",
        motor.speed, controller.setpoint, error, peak
    );
    if error <= 5 {
        println!("the motor settled on its setpoint");
    }
    println!(
        "wake-up lateness: min {} us, median {} us, max {} us",
        lateness.min(),
        lateness.median(),
        lateness.max
    );
    println!("period jitter: median {} us, max {} us", jitter.median(), jitter.max);
    println!("deadlines missed: {missed} of {ITERATIONS}");
}

/// Work that only gets the CPU when the loop doesn't want it.
fn background() {
    let mut x: u32 = 1;
    while !DONE.load(SeqCst) {
        for _ in 0..1000 {
            x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        }
        core::hint::black_box(x);
        // A look at the clock: on native_sim simulated time only passes as the kernel's called, so a
        // thread that never calls it stops time there, and the loop it's under never wakes.
        core::hint::black_box(time::cycles());
        BACKGROUND_ROUNDS.store(BACKGROUND_ROUNDS.load(SeqCst) + 1, SeqCst);
    }
}

hermes::thread!(CONTROL, stack = THREAD_STACK, priority = 2, control);
hermes::thread!(BACKGROUND, stack = THREAD_STACK, priority = 20, background);

fn entry() {
    println!(
        "Hermes control loop sample: every {} us, {} times, at {} ticks a second",
        PERIOD_US,
        ITERATIONS,
        hermes_config::SYS_CLOCK_TICKS_PER_SEC
    );
    println!("timed on a counter at {} Hz", time::cycles_per_sec());
    let interrupts = time::timer_interrupts();
    BACKGROUND.start();
    CONTROL.start();
    CONTROL.join();
    BACKGROUND.join();
    println!(
        "background work: {} rounds, between {} timer interrupts",
        BACKGROUND_ROUNDS.load(SeqCst),
        time::timer_interrupts().wrapping_sub(interrupts)
    );
    println!("done");
    hermes::exit(ExitCode::Success);
}

hermes::main!(entry);
