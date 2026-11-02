//! The kernel heap, through both its own API and Rust's `alloc` crate.
#![no_std]
#![no_main]

extern crate alloc;

use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, Ordering::SeqCst};
use hermes::irq;
use hermes::mem;
use hermes::sync::Semaphore;
use hermes::time::Timeout;
#[cfg(not(target_has_atomic = "ptr"))]
use hermes_arch_api::atomic::*;

// Thumb-1 is dense, and a Cortex-M0 has 16 KiB of RAM for all of this.
const THREAD_STACK: usize = if hermes_config::SMALL_RAM { 640 } else { 4096 };

fn assert_no_leak(body: impl FnOnce()) {
    let before = mem::stats();
    body();
    let after = mem::stats();
    assert_eq!(after.allocations, before.allocations);
    assert_eq!(after.free_bytes, before.free_bytes);
    mem::check().unwrap();
}

static WORKERS_DONE: AtomicU32 = AtomicU32::new(0);
static WORKERS_GO: Semaphore = Semaphore::new(0, 3);

fn worker(seed: u32) {
    WORKERS_GO.take(Timeout::Forever).unwrap();
    let mut state = seed | 1;
    let mut held: Vec<(Vec<u32>, u32)> = Vec::new();
    for round in 0..300 {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        if state % 3 != 0 || held.is_empty() {
            let mut block = Vec::new();
            block.resize(1 + (state % 64) as usize, round ^ seed);
            held.push((block, round ^ seed));
        } else {
            let (block, tag) = held.swap_remove((state as usize >> 4) % held.len());
            assert!(
                block.iter().all(|word| *word == tag),
                "another thread overwrote this block"
            );
        }
        if round % 16 == 0 {
            hermes::thread::yield_now();
        }
    }
    WORKERS_DONE.fetch_add(1, SeqCst);
}

fn worker_a() {
    worker(0x1234_5678);
}

fn worker_b() {
    worker(0x9abc_def1);
}

hermes::thread!(WORKER_A, stack = THREAD_STACK, priority = 3, worker_a);
hermes::thread!(WORKER_B, stack = THREAD_STACK, priority = 3, worker_b);

static IN_ISR_OK: AtomicU32 = AtomicU32::new(0);

fn allocate_in_isr() {
    let boxed = Box::new(0x55aa_u32);
    IN_ISR_OK.store(*boxed, SeqCst);
}

hermes::ktest! {
    fn the_heap_has_the_ram_the_image_left_over() {
        let stats = mem::stats();
        assert!(stats.capacity >= 1024 * 1024, "only {} bytes", stats.capacity);
        assert!(stats.free_bytes <= stats.capacity);
    }

    fn the_heap_memory_is_really_there_and_writable() {
        // Walking the far end proves the devicetree's idea of RAM matches the machine's.
        let stats = mem::stats();
        let size = stats.largest_free / 2;
        let memory = mem::alloc(size, 16).unwrap();
        // SAFETY: the allocation is `size` bytes long and exclusively ours.
        unsafe {
            let last = memory.as_ptr().add(size - 1);
            last.write_volatile(0xa5);
            memory.as_ptr().write_volatile(0x5a);
            assert_eq!(last.read_volatile(), 0xa5);
            assert_eq!(memory.as_ptr().read_volatile(), 0x5a);
            mem::free(memory);
        }
    }

    fn box_vec_string_and_collections_work() {
        assert_no_leak(|| {
            let boxed = Box::new([7u64; 32]);
            assert_eq!(boxed[31], 7);
            let mut numbers = Vec::new();
            for i in 0..1000u32 {
                numbers.push(i);
            }
            assert_eq!(numbers.iter().sum::<u32>(), 499_500);
            let mut text = String::from("hermes");
            text.push_str(" heap");
            assert_eq!(text.len(), 11);
            let mut queue = VecDeque::new();
            queue.push_back(1);
            queue.push_front(2);
            assert_eq!(queue.pop_back(), Some(1));
        });
    }

    fn large_alignments_are_real_addresses() {
        assert_no_leak(|| {
            for shift in 3..=20 {
                let align = 1usize << shift;
                let memory = mem::alloc(align, align).unwrap();
                assert!((memory.as_ptr() as usize).is_multiple_of(align));
                // SAFETY: the allocation has just been made, and isn't used again.
                unsafe { mem::free(memory) };
            }
        });
    }

    fn exhaustion_returns_an_error_rather_than_crashing() {
        assert_no_leak(|| {
            let too_big = mem::stats().capacity + 16;
            assert_eq!(mem::alloc(too_big, 16), Err(mem::AllocError::OutOfMemory));
            let mut held = Vec::new();
            let chunk = mem::stats().largest_free / 4;
            while let Ok(memory) = mem::alloc(chunk, 16) {
                held.push(memory);
            }
            assert!(held.len() >= 3);
            for memory in held {
                // SAFETY: allocated above, and not used again.
                unsafe { mem::free(memory) };
            }
        });
    }

    fn zeroed_memory_is_zero_even_after_reuse() {
        assert_no_leak(|| {
            let memory = mem::alloc(256, 16).unwrap();
            // SAFETY: 256 bytes, exclusively ours, then returned.
            unsafe {
                memory.as_ptr().write_bytes(0xff, 256);
                mem::free(memory);
            }
            let memory = mem::alloc_zeroed(256, 16).unwrap();
            // SAFETY: as above.
            unsafe {
                assert!(core::slice::from_raw_parts(memory.as_ptr(), 256).iter().all(|b| *b == 0));
                mem::free(memory);
            }
        });
    }

    fn threads_allocating_at_once_keep_their_blocks_intact() {
        assert_no_leak(|| {
            WORKERS_DONE.store(0, SeqCst);
            WORKER_A.start();
            WORKER_B.start();
            WORKERS_GO.give();
            WORKERS_GO.give();
            WORKER_A.join();
            WORKER_B.join();
            assert_eq!(WORKERS_DONE.load(SeqCst), 2);
        });
    }

    fn interrupt_handlers_can_allocate() {
        assert_no_leak(|| {
            irq::connect(irq::SOFT_LINE, 1, allocate_in_isr).unwrap();
            irq::raise_soft();
            while IN_ISR_OK.load(SeqCst) == 0 {
                hermes::thread::yield_now();
            }
            irq::disconnect(irq::SOFT_LINE);
            assert_eq!(IN_ISR_OK.load(SeqCst), 0x55aa);
        });
    }
}

hermes::ktest_main!("heap");
