//! A change of protection never takes a page away, not for a moment: a thread on another CPU reading the
//! pages all the while, with interrupts masked, where a fault has nobody to deal with it, reads on.
//! With demand paging the pages are pinned, which promises exactly that, and the same of the first write
//! once they're writable again. See §7.80 of the design.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicUsize, Ordering::SeqCst};
use hermes::mm::{self, MapFlags};
use hermes::smp::{ALL_CPUS, cpu_bit, current_cpu};
use hermes::thread::{set_current_cpu_mask, sleep};
use hermes_arch::Cpu;
use hermes_arch_api::Arch;
use hermes_drivers::memprot::Protection;
use hermes_drivers::memprot::window::PageMapper;

const PAGE: usize = 4096;
const PAGES: usize = 4;
const ROUNDS: usize = 3000;

static MEMORY: AtomicPtr<u8> = AtomicPtr::new(core::ptr::null_mut());
static STOP: AtomicBool = AtomicBool::new(false);
/// How many times the thread below has been through all the pages, and where it found itself.
static READS: AtomicUsize = AtomicUsize::new(0);
static WHERE: AtomicUsize = AtomicUsize::new(usize::MAX);

fn value(page: usize) -> u32 {
    0x600d_0000 + page as u32
}

/// Reads every page over and over, each time as a CPU that has nothing of it in its TLB, as any CPU may
/// at any time: so each read walks the tables, and finds what's in them at that moment.
fn reads_for_ever() {
    let memory = MEMORY.load(SeqCst);
    WHERE.store(current_cpu(), SeqCst);
    while !STOP.load(SeqCst) {
        let key = Cpu::irq_lock();
        for page in 0..PAGES {
            let word = memory.wrapping_add(page * PAGE).cast::<u32>();
            <Protection as PageMapper>::flush_page(word as usize);
            // SAFETY: mapped by the test, to read at least, for as long as this runs.
            let got = unsafe { word.read_volatile() };
            assert_eq!(got, value(page));
        }
        Cpu::irq_unlock(key);
        READS.fetch_add(1, SeqCst);
    }
}

hermes::thread!(READER, stack = 8192, priority = 10, reads_for_ever);

/// Lets the other CPU get on, so that what's next has something to race.
fn until_read_again() {
    let before = READS.load(SeqCst);
    let mut spins = 0u64;
    let mut slept = 0;
    while READS.load(SeqCst) == before {
        spins += 1;
        if spins.is_multiple_of(1 << 16) {
            sleep(1);
            slept += 1;
            assert!(slept < 60_000, "the reading thread isn't running");
        }
        core::hint::spin_loop();
    }
}

hermes::ktest! {
    fn pages_stay_readable_on_another_cpu_while_what_they_allow_changes() {
        let memory = mm::map_anon(PAGES * PAGE, MapFlags::RW.union(MapFlags::LOCK)).unwrap();
        for page in 0..PAGES {
            // SAFETY: just mapped.
            unsafe { memory.add(page * PAGE).cast::<u32>().write_volatile(value(page)) };
        }
        MEMORY.store(memory, SeqCst);
        set_current_cpu_mask(cpu_bit(0));
        READER.set_cpu_mask(cpu_bit(1));
        READER.start();
        until_read_again();
        for _ in 0..ROUNDS {
            // SAFETY: the other CPU only reads, which both of these allow.
            unsafe { mm::protect(memory, PAGES * PAGE, MapFlags::READ) }.unwrap();
            until_read_again();
            // SAFETY: as above.
            unsafe { mm::protect(memory, PAGES * PAGE, MapFlags::RW) }.unwrap();
            let key = Cpu::irq_lock();
            for page in 0..PAGES {
                // SAFETY: writable again, and it's what's there already.
                unsafe { memory.add(page * PAGE).cast::<u32>().write_volatile(value(page)) };
            }
            Cpu::irq_unlock(key);
        }
        STOP.store(true, SeqCst);
        READER.join();
        assert_eq!(WHERE.load(SeqCst), 1, "on another CPU than this");
        assert!(READS.load(SeqCst) >= ROUNDS, "read {} times", READS.load(SeqCst));
        set_current_cpu_mask(ALL_CPUS);
        // SAFETY: nothing uses it from here on.
        unsafe { mm::unmap(memory, PAGES * PAGE) }.unwrap();
    }
}

hermes::ktest_main!("protect_other_cpu");
