// What the paging tests share: a store they can see into, and patterns to fill pages with.

use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use hermes::mm::paging::{PageStore, RamStore, StoreError};
use hermes::sync::Semaphore;
use hermes::time::Timeout;


extern crate alloc;

pub const PAGE: usize = 4096;
pub const WORDS: usize = PAGE / 4;

/// What's in each word of a page, for a mapping's seed.
pub fn word(seed: u32, page: usize, word: usize) -> u32 {
    (seed ^ (page as u32).wrapping_mul(0x9e37_79b1)) ^ (word as u32).wrapping_mul(0x85eb_ca77)
}

pub fn fill(memory: *mut u8, pages: usize, seed: u32) {
    for page in 0..pages {
        fill_page(memory, page, seed);
    }
}

pub fn fill_page(memory: *mut u8, page: usize, seed: u32) {
    for at in 0..WORDS {
        // SAFETY: the test has it mapped, as writable.
        unsafe {
            memory
                .add(page * PAGE)
                .cast::<u32>()
                .add(at)
                .write_volatile(word(seed, page, at));
        }
    }
}

pub fn check_page(memory: *const u8, page: usize, seed: u32) {
    for at in 0..WORDS {
        // SAFETY: the test has it mapped.
        let got = unsafe { memory.add(page * PAGE).cast::<u32>().add(at).read_volatile() };
        assert_eq!(got, word(seed, page, at), "page {page} word {at}");
    }
}

pub fn check(memory: *const u8, pages: usize, seed: u32) {
    for page in 0..pages {
        check_page(memory, page, seed);
    }
}

pub struct Rand(pub u32);

impl Rand {
    pub fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        (self.0 as usize) % n
    }
}

/// How many times the store was used, whether writes should block, and so on.
pub static READS: AtomicUsize = AtomicUsize::new(0);
pub static WRITES: AtomicUsize = AtomicUsize::new(0);
/// Any operation waits at this, when it's on: arrive says it's here, and `leave` lets it go on.
pub static HOLD_READS: AtomicBool = AtomicBool::new(false);
pub static HOLD_WRITES: AtomicBool = AtomicBool::new(false);
pub static ARRIVED: Semaphore = Semaphore::new(0, 16);
pub static LEAVE: Semaphore = Semaphore::new(0, 16);

/// Puts a store under test control.
pub struct Spy<S>(pub S);

impl<S: PageStore> PageStore for Spy<S> {
    fn slots(&self) -> usize {
        self.0.slots()
    }

    fn read(&mut self, slot: usize, page: &mut [u8]) -> Result<(), StoreError> {
        READS.fetch_add(1, SeqCst);
        if HOLD_READS.load(SeqCst) {
            ARRIVED.give();
            LEAVE.take(Timeout::Forever).unwrap();
        }
        self.0.read(slot, page)
    }

    fn write(&mut self, slot: usize, page: &[u8]) -> Result<(), StoreError> {
        WRITES.fetch_add(1, SeqCst);
        if HOLD_WRITES.load(SeqCst) {
            ARRIVED.give();
            LEAVE.take(Timeout::Forever).unwrap();
        }
        self.0.write(slot, page)
    }
}

/// Only ever one, with only the tests' threads in turn.
pub struct Once<T>(pub UnsafeCell<Option<T>>);

// SAFETY: as just said.
unsafe impl<T> Sync for Once<T> {}

pub fn ram_store(pages: usize) -> Spy<RamStore<alloc::vec::Vec<u8>>> {
    Spy(RamStore::new(alloc::vec![0xa5; pages * PAGE]))
}
