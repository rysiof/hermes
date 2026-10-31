//! Demand paging onto a real disk: what's written out is really there, and comes back from there, with
//! threads blocking in the driver while others get on with it. A disk on the board where there's a
//! transport, and in the heap where there isn't.
#![no_std]
#![no_main]

include!("paging_common.rs");

use core::sync::atomic::AtomicPtr;
use hermes::mm::paging::{self, DiskStore, page_out};
use hermes::mm::{self, MapFlags};
use hermes::storage::{BlockDevice, SECTOR_SIZE};
use hermes::thread::yield_now;

const FRAMES: usize = hermes_config::MM_FRAMES as usize;
const PAGES: usize = FRAMES * 4;
const THREAD_STACK: usize = 16 * 1024;

#[cfg(CONFIG_VIRTIO_BLK)]
type Disk = hermes_drivers::storage::virtio_blk::VirtioDisk;
#[cfg(not(CONFIG_VIRTIO_BLK))]
type Disk = hermes::storage::RamDisk<alloc::vec::Vec<u8>>;

#[cfg(CONFIG_VIRTIO_BLK)]
fn open() -> Disk {
    hermes::storage::virtio_disk("virtio_blk0").unwrap()
}

#[cfg(not(CONFIG_VIRTIO_BLK))]
fn open() -> Disk {
    hermes::storage::ram_disk(PAGES * 3 * PAGE)
}

/// As the store's been handed over, this is the way to look at the disk from outside it, while nothing's
/// paging.
struct Watched(*mut DiskStore<Disk>);

impl PageStore for Watched {
    fn slots(&self) -> usize {
        // SAFETY: the box in `setup`, never freed, and paging has one thread in here at a time.
        unsafe { &*self.0 }.slots()
    }
    fn read(&mut self, slot: usize, page: &mut [u8]) -> Result<(), StoreError> {
        READS.fetch_add(1, SeqCst);
        // SAFETY: as above.
        unsafe { &mut *self.0 }.read(slot, page)
    }
    fn write(&mut self, slot: usize, page: &[u8]) -> Result<(), StoreError> {
        WRITES.fetch_add(1, SeqCst);
        // SAFETY: as above.
        unsafe { &mut *self.0 }.write(slot, page)
    }
}

static STORE: AtomicPtr<DiskStore<Disk>> = AtomicPtr::new(core::ptr::null_mut());

fn setup() {
    static DONE: AtomicBool = AtomicBool::new(false);
    if !DONE.swap(true, SeqCst) {
        let store = alloc::boxed::Box::into_raw(alloc::boxed::Box::new(DiskStore::new(open(), 0, PAGES * 3)));
        STORE.store(store, SeqCst);
        paging::set_store(Watched(store));
    }
}

fn map(pages: usize) -> *mut u8 {
    setup();
    mm::map_anon(pages * PAGE, MapFlags::RW).unwrap()
}

fn unmap(memory: *mut u8, pages: usize) {
    // SAFETY: the test is done with it.
    unsafe { mm::unmap(memory, pages * PAGE) }.unwrap();
}

/// Reads what the disk has, without going near paging. Whether a page's first word is at the start of
/// some slot says it's been written there.
fn slots_holding(seed: u32, pages: usize) -> usize {
    // SAFETY: as on `Watched`, with this test not paging for now, and no other thread running.
    let disk = unsafe { &mut *STORE.load(SeqCst) };
    let mut sector = [0u8; SECTOR_SIZE];
    let mut found = 0;
    for slot in 0..disk.slots() {
        disk.disk().read(slot as u64 * 8, &mut sector).unwrap();
        let first = u32::from_le_bytes([sector[0], sector[1], sector[2], sector[3]]);
        if (0..pages).any(|page| first == word(seed, page, 0)) {
            found += 1;
        }
    }
    found
}

static SHARED: AtomicPtr<u8> = AtomicPtr::new(core::ptr::null_mut());
const RACER_PAGES: usize = PAGES / 2;

fn racer(index: usize) {
    let base = SHARED.load(SeqCst).wrapping_add(index * RACER_PAGES * PAGE);
    let seed = 0x7777_7777 + index as u32;
    fill(base, RACER_PAGES, seed);
    let mut rand = Rand(0x4242 + index as u32);
    for round in 0..RACER_PAGES * 8 {
        check_page(base, rand.below(RACER_PAGES), seed);
        if round % 16 == 0 {
            yield_now();
        }
    }
    check(base, RACER_PAGES, seed);
}

fn racer_0() {
    racer(0);
}
fn racer_1() {
    racer(1);
}

hermes::thread!(RACER_0, stack = THREAD_STACK, priority = 10, racer_0);
hermes::thread!(RACER_1, stack = THREAD_STACK, priority = 10, racer_1);

/// The whole mapping in common: all that's different is which order they want it in, so they get in each
/// other's way on the same pages, with the one reading from the disk blocked, and the other waiting.
fn same_pages_up() {
    let base = SHARED.load(SeqCst);
    for page in 0..PAGES {
        check_page(base, page, 0x3333);
    }
}

fn same_pages_too() {
    let base = SHARED.load(SeqCst);
    for page in 0..PAGES {
        check_page(base, page, 0x3333);
    }
}

hermes::thread!(SAME_0, stack = THREAD_STACK, priority = 10, same_pages_up);
hermes::thread!(SAME_1, stack = THREAD_STACK, priority = 10, same_pages_too);

hermes::ktest! {
    fn what_goes_out_is_on_the_disk_and_comes_back_from_it() {
        let memory = map(PAGES);
        fill(memory, PAGES, 0x5a5a_5a5a);
        page_out(memory, PAGES * PAGE).unwrap();
        assert_eq!(slots_holding(0x5a5a_5a5a, PAGES), PAGES, "each page is in a slot of its own");
        // They're all from the disk now, as frames have held other things since, which aren't these.
        let other = mm::map_anon(FRAMES * PAGE, MapFlags::RW).unwrap();
        fill(other, FRAMES, 0x1111_2222);
        let reads = READS.load(SeqCst);
        check(memory, PAGES, 0x5a5a_5a5a);
        assert!(READS.load(SeqCst) - reads >= PAGES, "those were read");
        unmap(other, FRAMES);
        unmap(memory, PAGES);
    }

    fn threads_blocked_on_the_disk_leave_others_to_it() {
        let memory = map(PAGES);
        SHARED.store(memory, SeqCst);
        let before = paging::stats();
        RACER_0.start();
        RACER_1.start();
        RACER_0.join();
        RACER_1.join();
        let after = paging::stats();
        assert!(after.dirty_evictions - before.dirty_evictions >= (PAGES - FRAMES) as u64, "{after:?}");
        assert!(after.page_ins - before.page_ins >= (PAGES - FRAMES) as u64, "{after:?}");
        unmap(memory, PAGES);
        assert_eq!(mm::free_frames(), FRAMES);
    }

    fn two_threads_after_the_same_pages_read_each_one_once() {
        let memory = map(PAGES);
        fill(memory, PAGES, 0x3333);
        page_out(memory, PAGES * PAGE).unwrap();
        SHARED.store(memory, SeqCst);
        SAME_0.start();
        SAME_1.start();
        SAME_0.join();
        SAME_1.join();
        check(memory, PAGES, 0x3333);
        unmap(memory, PAGES);
    }
}

hermes::ktest_main!("paging_disk");
