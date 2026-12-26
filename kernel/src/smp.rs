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

/// How many times other CPUs have asked `cpu` to forget what its TLB has, since the start. An emulator's TLB
/// never keeps what this is for, so a test of who's told of a change counts the asking.
#[cfg(any(CONFIG_USERSPACE, CONFIG_MM))]
pub fn shootdowns_asked_of(cpu: usize) -> u32 {
    shootdown::asked_of(cpu)
}

/// What a CPU does each time round while it spins for a lock, with interrupts masked: answering what
/// the CPU holding the kernel's lock may be waiting for, which an interrupt can't bring it now. That's a
/// [`shootdown`]: without this, a CPU spinning for the lock and the CPU holding it, waiting for the
/// first to leave a map or forget a page, would wait for each other forever.
pub(crate) fn while_spinning() {
    #[cfg(any(CONFIG_USERSPACE, CONFIG_MM))]
    shootdown::answer();
}

/// A CPU holding the lock changes what other CPUs' memory protection may have cached: a domain's map or
/// its regions, while another CPU is in that domain (a thread of it running in user mode there, or
/// making a system call, or a kernel thread there after one, which leaves the map as it was); or, for
/// `hermes::mm`, a page's entry in a window, which any CPU's TLB can hold. The other CPU is told by an
/// interrupt, and the first waits until it's put the map now in force in force again, which discards
/// what its TLB had, as `MemProtect::reload` says, before the old tables or the page's frame can go to
/// anything else: it could be walking them, or writing there. Zephyr does this for x86 with
/// `z_x86_tlb_ipi`. Waiting with the lock held is safe as long as nothing this needs from another CPU
/// is behind the lock or a masked interrupt, so a CPU spinning for a lock answers as it spins, and an
/// interrupt answers before it takes the lock.
#[cfg(any(CONFIG_USERSPACE, CONFIG_MM))]
pub(crate) mod shootdown {
    use crate::thread::CPUS;
    use crate::{Arch, Cpu};
    use core::sync::atomic::{AtomicU32, Ordering};
    use hermes_drivers::intc::{Controller, Intc};
    use hermes_drivers::memprot::{MemProtect, Protection};
    use hermes_kcore::smp::{CpuMask, cpu_bit};

    /// How many times each CPU has been asked, and how many it's answered.
    static ASKED: [AtomicU32; CPUS] = [const { AtomicU32::new(0) }; CPUS];
    static ANSWERED: [AtomicU32; CPUS] = [const { AtomicU32::new(0) }; CPUS];

    pub(super) fn asked_of(cpu: usize) -> u32 {
        ASKED[cpu].load(Ordering::Relaxed)
    }

    /// Under the lock: asks each of `cpus`, then waits for all of them.
    pub(crate) fn others(cpus: CpuMask) {
        let asked = |cpu| cpus & cpu_bit(cpu) != 0;
        for cpu in (0..CPUS).filter(|&cpu| asked(cpu)) {
            // After what the driver published, which this orders before the question.
            ASKED[cpu].fetch_add(1, Ordering::Release);
            Intc::send_ipi(cpu);
        }
        for cpu in (0..CPUS).filter(|&cpu| asked(cpu)) {
            while ANSWERED[cpu].load(Ordering::Acquire) != ASKED[cpu].load(Ordering::Relaxed) {
                core::hint::spin_loop();
            }
        }
    }

    /// Under the lock: every CPU that's started but this one, for what's on every map.
    #[cfg(CONFIG_MM)]
    pub(crate) fn everyone_else() {
        others(super::online_mask() & !cpu_bit(Cpu::cpu_id()));
    }

    /// Under the lock: every CPU that's started, this one too, for what was changed in more than one hold of
    /// the lock. Between two of them a thread can be moved, and then this CPU isn't the one that forgot what
    /// changed before that.
    #[cfg(CONFIG_MM)]
    pub(crate) fn everyone() {
        Protection::reload();
        everyone_else();
    }

    /// With interrupts masked, on any CPU but the one asking: answers, if it's been asked. Without the
    /// lock: at the start of each interrupt, and while spinning for a lock.
    pub(crate) fn answer() {
        let me = Cpu::cpu_id();
        let asked = ASKED[me].load(Ordering::Acquire);
        if ANSWERED[me].load(Ordering::Relaxed) != asked {
            Protection::reload();
            ANSWERED[me].store(asked, Ordering::Release);
        }
    }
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
