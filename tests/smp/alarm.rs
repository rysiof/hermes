//! Only the first CPU can set the timer. With no slices to keep a tick going, it only looks every
//! tenth of a second, so a short wait from another CPU only ends on time if that CPU tells it.
#![no_std]
#![no_main]

use hermes::smp::cpu_bit;
use hermes::thread::{set_current_cpu_mask, sleep};
use hermes::time::now;

const SAMPLES: u32 = 30;
/// Half the interval the first CPU would otherwise take to look. A busy host can make any one wait
/// as long as this, but not most of them. With nothing said, they each take as long as that interval.
const SHORT_TICKS: u64 = hermes_config::SYS_CLOCK_TICKS_PER_SEC as u64 / 20;
const ENOUGH: u32 = 5;

hermes::ktest! {
    fn a_short_wait_on_another_cpu_ends_soon() {
        for cpu in 1..hermes_config::MP_MAX_NUM_CPUS as usize {
            set_current_cpu_mask(cpu_bit(cpu));
            let mut short = 0;
            for _ in 0..SAMPLES {
                let start = now();
                sleep(2);
                let elapsed = now() - start;
                assert!(elapsed >= 2, "slept short");
                if elapsed < SHORT_TICKS {
                    short += 1;
                }
            }
            assert!(short >= ENOUGH, "only {} of them were short on CPU {}", short, cpu);
        }
    }
}

hermes::ktest_main!("smp_alarm");
