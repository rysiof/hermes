// What the tests of who's told of a change share: a count of the asking.

use hermes::smp::{cpu_bit, online_cpus, shootdowns_asked_of};
use hermes::thread::set_current_cpu_mask;

const PAGE: usize = 4096;
/// RISC-V's TLBs may remember that there was nothing at an address. Arm's and x86's may not.
const FOR_A_NEW_MAPPING: u32 = if cfg!(target_arch = "riscv64") { 1 } else { 0 };

/// Does `change` on CPU 0, and says how many times each other CPU was asked to forget, which has to be the
/// same for all of them, and none of them this one.
fn asked_during<T>(change: impl FnOnce() -> T) -> (T, u32) {
    set_current_cpu_mask(cpu_bit(0));
    let cpus = online_cpus();
    assert!(cpus > 1);
    let mut before = [0; 16];
    for (cpu, count) in before.iter_mut().enumerate().take(cpus) {
        *count = shootdowns_asked_of(cpu);
    }
    let result = change();
    let asked = |cpu: usize| shootdowns_asked_of(cpu).wrapping_sub(before[cpu]);
    assert_eq!(asked(0), 0, "the CPU that made the change asked itself");
    for cpu in 1..cpus {
        assert_eq!(asked(cpu), asked(1), "CPU {cpu} and CPU 1 weren't told the same");
    }
    (result, asked(1))
}
