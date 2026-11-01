//! The kernel's own map is every CPU's, not only the first's: code can't be written to from any of them.
//! So this ends in the fault that causes. Without it, it goes on to the panic that says it didn't.
#![no_std]
#![no_main]

use hermes::smp::cpu_bit;
use hermes::thread::set_current_cpu_mask;

fn target() {}

hermes::ktest! {
    fn writing_code_on_another_cpu_faults() {
        set_current_cpu_mask(cpu_bit(hermes_config::MP_MAX_NUM_CPUS as usize - 1));
        // SAFETY: it isn't. This is what's being tested.
        unsafe { (target as *const () as *mut u8).write_volatile(0) };
        panic!("the write went through");
    }
}

hermes::ktest_main!("smp_protection");
