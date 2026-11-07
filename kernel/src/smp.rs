//! Several CPUs: `CONFIG_SMP`. See §7.25 of the design.
//!
//! ```ignore
//! println!("on CPU {} of {}", hermes::smp::current_cpu(), hermes::smp::online_cpus());
//! WORKER.set_cpu_mask(hermes::smp::cpu_bit(1));
//! WORKER.start();
//! ```

use crate::lock::KernelGuard;
use crate::thread::{CPUS, Stack};
use crate::{Arch, Cpu};
use core::sync::atomic::{AtomicU16, Ordering};
use hermes_drivers::intc::{Controller, Intc};
pub use hermes_kcore::smp::{ALL_CPUS, CpuMask, cpu_bit};

/// Which CPUs have started, which they do before `main` is called.
static ONLINE: AtomicU16 = AtomicU16::new(1);

/// Which CPU this is running on. Without interrupts masked or a mask keeping the thread where it is,
/// it could already be on another by the time this returns.
pub fn current_cpu() -> usize {
    Cpu::cpu_id()
}

/// How many CPUs have started.
pub fn online_cpus() -> usize {
    ONLINE.load(Ordering::Acquire).count_ones() as usize
}

pub(crate) fn online_mask() -> CpuMask {
    ONLINE.load(Ordering::Acquire)
}

/// What a CPU does each time round while it spins for a lock, with interrupts masked: answering what
/// the CPU holding the kernel's lock may be waiting for, which an interrupt can't bring it now. That's a
/// memory domain's shootdown, from `domain`: without this, a CPU spinning for the lock and the CPU
/// holding it, waiting for the first to leave a map, would wait for each other forever.
pub(crate) fn while_spinning() {
    #[cfg(CONFIG_USERSPACE)]
    crate::domain::answer_shootdown();
}

const SECONDARY_BOOT_STACK: usize = 8192;
/// The first CPU's are those it always has, so these are one short.
const OTHERS: usize = CPUS - 1;

static BOOT_STACKS: [Stack<SECONDARY_BOOT_STACK>; OTHERS] = [const { Stack::new() }; OTHERS];
static IDLE_STACKS: [Stack<{ hermes_config::IDLE_STACK_SIZE as usize }>; OTHERS] = [const { Stack::new() }; OTHERS];

pub(crate) fn idle_stack(cpu: usize) -> (*mut u8, usize) {
    IDLE_STACKS[cpu - 1].region()
}

/// How many times to look for a CPU, a tick apart, before giving up on it. It isn't a matter of time
/// so much as of it having happened: QEMU can be very slow to get to a CPU on a busy machine.
const START_ATTEMPTS: u32 = 60_000;

/// Starts each of the other CPUs, one at a time, and waits for it. Runs on the main thread, before
/// anything else does, so nothing in `POST_KERNEL` or later has to think about CPUs coming up.
pub(crate) fn start_secondaries() {
    for cpu in 1..CPUS {
        let (stack, size) = BOOT_STACKS[cpu - 1].region();
        // SAFETY: stays one past the end of a stack this CPU alone will use.
        let top = unsafe { stack.add(size) };
        assert!(Cpu::start_cpu(cpu, top), "the machine won't start CPU {}", cpu);
        let mut attempts = 0;
        while ONLINE.load(Ordering::Acquire) & cpu_bit(cpu) == 0 {
            attempts += 1;
            assert!(attempts < START_ATTEMPTS, "CPU {} never came up", cpu);
            crate::thread::sleep_ticks(1);
        }
    }
}

/// Where a CPU other than the first ends up, on the stack it was started with, with interrupts masked.
#[unsafe(no_mangle)]
extern "C" fn hermes_secondary_main() -> ! {
    Cpu::init_secondary();
    #[cfg(CONFIG_SRAM_REGION_PERMISSIONS)]
    {
        use hermes_drivers::memprot::{MemProtect, Protection};
        Protection::init_secondary();
    }
    Intc::init_secondary();
    let _guard = KernelGuard::lock();
    ONLINE.fetch_or(cpu_bit(Cpu::cpu_id()), Ordering::Release);
    // Off to whatever's best, which is its idle thread if nothing else. The boot stack's finished with.
    Cpu::reschedule();
    unreachable!("scheduler returned to a CPU's boot");
}
