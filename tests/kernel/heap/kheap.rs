//! Heaps of their own, `k_heap`: allocations that wait for room, reallocation, alignment, statistics, and
//! several heaps behind one allocator (`MULTI_HEAP`). With `SYS_HEAP_HARDENING_FULL`, a write past the end of
//! an allocation is found when it's freed. Workers above main run as soon as they're started, and until
//! they block, so main finds them waiting.
#![no_std]
#![no_main]

use core::ptr::NonNull;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering::SeqCst};
use hermes::kheap::multi::{Entry, MultiHeap, first_with_room};
use hermes::kheap::{HeapError, KHeap};
use hermes::thread::{Thread, sleep};
use hermes::time::{Timeout, millis_to_ticks, now};
#[cfg(not(target_has_atomic = "ptr"))]
use hermes_arch_api::atomic::*;

const THREAD_STACK: usize = if hermes_config::SMALL_RAM { 768 } else { 4096 };
const BYTES: usize = 1024;

hermes::k_heap_define!(HEAP, BYTES);
hermes::k_heap_define!(FAST, 512);
hermes::k_heap_define!(SLOW, 2048);

const KIND_FAST: usize = 1;
const KIND_SLOW: usize = 2;

static MEMORY: MultiHeap<2> = MultiHeap::new(first_with_room);

fn fill(memory: NonNull<u8>, bytes: usize, value: u8) {
    // SAFETY: the caller's allocation of at least `bytes`.
    unsafe { memory.as_ptr().write_bytes(value, bytes) };
}

fn holds(memory: NonNull<u8>, bytes: usize, value: u8) -> bool {
    // SAFETY: as for `fill`.
    (0..bytes).all(|i| unsafe { memory.as_ptr().add(i).read() } == value)
}

/// Takes everything the heap has, in pieces, and says how many.
fn take_all(heap: &'static KHeap, pieces: &mut [Option<NonNull<u8>>]) -> usize {
    let mut taken = 0;
    for piece in pieces.iter_mut() {
        match heap.alloc(64, Timeout::NoWait) {
            Ok(memory) => {
                *piece = Some(memory);
                taken += 1;
            }
            Err(error) => {
                assert_eq!(error, HeapError::WouldBlock);
                break;
            }
        }
    }
    taken
}

fn give_back(heap: &'static KHeap, pieces: &mut [Option<NonNull<u8>>]) {
    for piece in pieces.iter_mut() {
        if let Some(memory) = piece.take() {
            // SAFETY: from this heap, and finished with.
            unsafe { heap.free(memory) };
        }
    }
}

static GOT: AtomicUsize = AtomicUsize::new(0);
static WAITED: AtomicBool = AtomicBool::new(false);
static WAITER_RESULT: AtomicU32 = AtomicU32::new(0);

fn wait_for_room() {
    WAITED.store(true, SeqCst);
    match HEAP.alloc(64, Timeout::Forever) {
        Ok(memory) => GOT.store(memory.as_ptr() as usize, SeqCst),
        Err(_) => WAITER_RESULT.store(1, SeqCst),
    }
}

hermes::thread!(WAITER, stack = THREAD_STACK, priority = 5, wait_for_room);

fn wait_briefly() {
    let start = now();
    let result = HEAP.alloc(64, Timeout::from_millis(30));
    let waited = now() - start;
    WAITER_RESULT.store(
        match result {
            Err(HeapError::TimedOut) if waited >= millis_to_ticks(30) => 2,
            Err(HeapError::TimedOut) => 3,
            _ => 4,
        },
        SeqCst,
    );
}

hermes::thread!(BRIEF, stack = THREAD_STACK, priority = 5, wait_briefly);

fn start_and_wait(thread: &'static Thread) {
    thread.start();
}

hermes::ktest! {
    fn allocations_are_distinct_aligned_and_counted() {
        let before = HEAP.stats();
        let a = HEAP.alloc(100, Timeout::NoWait).unwrap();
        let b = HEAP.aligned_alloc(128, 40, Timeout::NoWait).unwrap();
        assert_eq!(b.as_ptr() as usize % 128, 0);
        assert!(HEAP.contains(a) && HEAP.contains(b));
        fill(a, 100, 0xaa);
        fill(b, 40, 0xbb);
        assert!(holds(a, 100, 0xaa) && holds(b, 40, 0xbb));
        let during = HEAP.stats();
        assert_eq!(during.allocations, before.allocations + 2);
        assert!(during.allocated_bytes >= before.allocated_bytes + 140);
        assert!(during.peak_allocated_bytes >= during.allocated_bytes);
        // SAFETY: both are this heap's, and finished with.
        unsafe {
            HEAP.free(a);
            HEAP.free(b);
        }
        let after = HEAP.stats();
        assert_eq!(after.allocated_bytes, before.allocated_bytes);
        assert_eq!(after.peak_allocated_bytes, during.peak_allocated_bytes);
        HEAP.reset_peak();
        assert_eq!(HEAP.stats().peak_allocated_bytes, after.allocated_bytes);
        assert_eq!(HEAP.aligned_alloc(3, 8, Timeout::NoWait), Err(HeapError::BadRequest));
        assert_eq!(HEAP.alloc(BYTES * 2, Timeout::NoWait), Err(HeapError::WouldBlock));
        let zeroed = HEAP.calloc(10, 7, Timeout::NoWait).unwrap();
        assert!(holds(zeroed, 70, 0));
        // SAFETY: as above.
        unsafe { HEAP.free(zeroed) };
        HEAP.check().unwrap();
    }

    fn an_allocation_waits_for_a_free_and_gets_it() {
        let mut pieces = [None; 32];
        assert!(take_all(&HEAP, &mut pieces) > 0);
        GOT.store(0, SeqCst);
        WAITER_RESULT.store(0, SeqCst);
        start_and_wait(&WAITER);
        assert!(WAITED.load(SeqCst));
        sleep(10);
        assert_eq!(GOT.load(SeqCst), 0, "it got memory from a full heap");
        // Freeing one piece is room for it.
        let freed = pieces[3].take().unwrap();
        // SAFETY: from this heap, and finished with.
        unsafe { HEAP.free(freed) };
        WAITER.join();
        assert_eq!(WAITER_RESULT.load(SeqCst), 0);
        let got = GOT.load(SeqCst);
        assert_eq!(got, freed.as_ptr() as usize, "the waiter got what was freed");
        // SAFETY: the waiter's, and it's done.
        unsafe { HEAP.free(NonNull::new(got as *mut u8).unwrap()) };
        give_back(&HEAP, &mut pieces);
        HEAP.check().unwrap();
    }

    fn a_wait_for_room_times_out() {
        let mut pieces = [None; 32];
        take_all(&HEAP, &mut pieces);
        WAITER_RESULT.store(0, SeqCst);
        BRIEF.start();
        BRIEF.join();
        assert_eq!(WAITER_RESULT.load(SeqCst), 2, "1 is never, 3 too soon, 4 not a timeout");
        give_back(&HEAP, &mut pieces);
    }

    fn reallocation_keeps_the_contents_in_place_or_moved() {
        let a = HEAP.alloc(20, Timeout::NoWait).unwrap();
        fill(a, 20, 0x11);
        let usable = HEAP.usable_size(a).unwrap();
        assert!(usable >= 20);
        // Within what it has, it stays.
        // SAFETY: `a` is this heap's, and only the result is used after.
        let same = unsafe { HEAP.realloc(a, usable, Timeout::NoWait) }.unwrap();
        assert_eq!(same, a);
        // Somewhere bigger, it moves, with what it held.
        // SAFETY: as above.
        let moved = unsafe { HEAP.realloc(same, 600, Timeout::NoWait) }.unwrap();
        assert!(holds(moved, 20, 0x11));
        assert!(HEAP.usable_size(moved).unwrap() >= 600);
        // Too big for the heap: refused, and the old one is still there and whole.
        // SAFETY: as above.
        assert_eq!(unsafe { HEAP.realloc(moved, BYTES * 4, Timeout::NoWait) }, Err(HeapError::WouldBlock));
        assert!(holds(moved, 20, 0x11));
        // SAFETY: still this heap's.
        unsafe { HEAP.free(moved) };
        HEAP.check().unwrap();
    }

    fn a_multi_heap_takes_from_the_heap_it_is_asked_for_and_frees_to_it() {
        static ADDED: AtomicBool = AtomicBool::new(false);
        if !ADDED.load(SeqCst) {
            ADDED.store(true, SeqCst);
            MEMORY.add(&FAST, KIND_FAST).unwrap();
            MEMORY.add(&SLOW, KIND_SLOW).unwrap();
        }
        let fast = MEMORY.alloc(KIND_FAST, 100).unwrap();
        let slow = MEMORY.aligned_alloc(KIND_SLOW, 64, 100).unwrap();
        assert!(FAST.contains(fast) && SLOW.contains(slow));
        assert_eq!(slow.as_ptr() as usize % 64, 0);
        let entry: Entry = MEMORY.heap_of(slow).unwrap();
        assert_eq!(entry.data, KIND_SLOW);
        assert!(MEMORY.alloc(KIND_FAST, 4096).is_none(), "the fast heap can't hold that, and that's what was asked for");
        assert!(MEMORY.alloc(7, 16).is_none(), "no heap of that kind");
        let in_use = (FAST.stats().allocations, SLOW.stats().allocations);
        // SAFETY: both from the multi-heap, and finished with.
        unsafe {
            MEMORY.free(fast);
            MEMORY.free(slow);
        }
        assert_eq!(FAST.stats().allocations, in_use.0 - 1);
        assert_eq!(SLOW.stats().allocations, in_use.1 - 1);
        // Reallocation can move it to another kind.
        let fast = MEMORY.alloc(KIND_FAST, 32).unwrap();
        fill(fast, 32, 0x77);
        // SAFETY: from the multi-heap, and only the result is used after.
        let slow = unsafe { MEMORY.aligned_realloc(KIND_SLOW, fast, 16, 1000) }.unwrap();
        assert!(SLOW.contains(slow) && holds(slow, 32, 0x77));
        // SAFETY: as above.
        unsafe { MEMORY.free(slow) };
    }
}

hermes::ktest_main!("kheap");
