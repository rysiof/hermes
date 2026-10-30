//! Never stops of its own accord, and never calls the kernel.
#![no_std]
#![no_main]

fn main() {
    hermes_user::uprintln!("spinning");
    let mut count = 0usize;
    loop {
        count = core::hint::black_box(count + 1);
        // The simulator only takes interrupts at the kernel's preemption points.
        if cfg!(target_os = "linux") {
            hermes_user::yield_now();
        }
    }
}

hermes_user::app!(name = "spin", stack = 8192, priority = 28, main);
