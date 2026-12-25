//! A kernel thread's stack from `hermes::mm` has a guard page: overflowing it ends the image, with the
//! real reason, however it was going to go on. With several CPUs, on one that isn't the first: what a CPU
//! needs to take that fault, such as x86-64's stack for a double fault, is each CPU's own.
//! verifies: HRM-STACK-004
#![no_std]
#![no_main]

use hermes::mm;
use hermes::thread::Thread;

fn region() -> (*mut u8, usize) {
    mm::map_stack(8192).unwrap()
}

#[inline(never)]
#[allow(unconditional_recursion)] // Going off the end of the stack is the point.
fn recurse(depth: usize) -> usize {
    let mut frame = [0u8; 128];
    frame[depth % 128] = depth as u8;
    // Only the use of the array stops this from being turned into a loop.
    let below = recurse(depth + 1);
    below + core::hint::black_box(&frame)[depth % 128] as usize
}

fn overflows() {
    hermes::println!("{}", recurse(0));
}

static OVERFLOWS: Thread = Thread::new(overflows, region, 5);

hermes::ktest! {
    fn breaks_the_rule() {
        #[cfg(CONFIG_SCHED_CPU_MASK)]
        {
            hermes::thread::set_current_cpu_mask(hermes::smp::cpu_bit(0));
            OVERFLOWS.set_cpu_mask(hermes::smp::cpu_bit(1));
        }
        OVERFLOWS.start();
        OVERFLOWS.join();
        hermes::println!("still here, so nothing stopped it");
    }
}

hermes::ktest_main!("guard");
