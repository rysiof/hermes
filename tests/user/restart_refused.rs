//! An interrupt that ends the thread it came in on and starts it again would start it on the stack it's going back
//! to. It can't wait for the thread to leave, so it's refused. With several CPUs the thread is on another here, which
//! an interrupt could wait for, if that CPU weren't waiting for this one. So that's refused as well, and with one of
//! them it's the first again. See §7.25 of the design.
//! verifies: HRM-THREAD-003
#![no_std]
#![no_main]

use hermes::domain::MemDomain;
use hermes::sync::Timer;
use hermes::thread::{current, sleep};

static DOMAIN: MemDomain = MemDomain::new();

/// Where the thread is, with the timer's interrupt on the first CPU.
#[cfg(CONFIG_SCHED_CPU_MASK)]
const ITS_CPU: usize = if hermes_config::MP_MAX_NUM_CPUS > 1 { 1 } else { 0 };
const ELSEWHERE: bool = hermes_config::MP_MAX_NUM_CPUS > 1;

fn spins() {
    loop {
        core::hint::spin_loop();
    }
}

hermes::user_thread!(SPINS, stack = 8192, domain = &DOMAIN, priority = 20, spins);

fn kills_and_starts() {
    if ELSEWHERE || SPINS.id() == Some(current()) {
        SPINS.kill();
        SPINS.start();
    }
}

hermes::ktest! {
    fn breaks_the_rule() {
        static TICK: Timer = Timer::new(Some(kills_and_starts));
        #[cfg(CONFIG_SCHED_CPU_MASK)]
        SPINS.set_cpu_mask(hermes::smp::cpu_bit(ITS_CPU));
        SPINS.start();
        sleep(20);
        TICK.start(1, 1).unwrap();
        sleep(500);
        TICK.stop();
    }
}

hermes::ktest_main!("user_restart_refused");
