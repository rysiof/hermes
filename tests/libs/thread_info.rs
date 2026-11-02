//! Names, stacks and their use, CPU time, per-thread values, threads from the heap, deadlocks refused,
//! and the list of objects. On together, as that's the most that can be added to the thread path.
#![no_std]
#![no_main]

#[macro_use]
mod common;

use common::{order, take_order};
use core::cell::Cell;
use core::sync::atomic::{AtomicU32, Ordering::SeqCst};
use hermes::obj_core::{self, ObjError, ObjKind};
use hermes::sync::{MsgQueue, Mutex, MutexError, Semaphore, WaitError};
use hermes::thread::dynamic::{self, SpawnError};
use hermes::thread::local::ThreadLocal;
use hermes::thread::{
    ThreadEnd, current, name, runtime_stats, runtime_stats_all, set_name, sleep, stack_info, stack_unused,
};
use hermes::time::Timeout;

workers!(P5 5, P6 6, P7 7);

static VALUE: AtomicU32 = AtomicU32::new(0);
const WORKER_STACK: usize = 8192;

/// Uses about this much stack, in a way the compiler can't take out.
#[inline(never)]
fn use_stack<const N: usize>() {
    let mut buffer = [0x5au8; N];
    core::hint::black_box(&mut buffer);
}

hermes::ktest! {
    fn threads_are_called_what_their_statics_are_until_told_otherwise() {
        P5.run(|| {
            let id = current();
            assert_eq!(name(id).unwrap().as_str(), "THREAD", "from the declaration");
            assert!(set_name(id, "worker"));
            assert_eq!(name(id).unwrap().as_str(), "worker");
            // The limit in this image's configuration is 8 bytes, and that's an e with an accent at 8 and 9.
            assert!(set_name(id, "1234567\u{e9}"));
            assert_eq!(name(id).unwrap().as_str(), "1234567", "cut off at a character, not in one");
            assert!(set_name(id, ""));
            assert_eq!(name(id).unwrap().as_str(), "");
        });
        P5.join();
        assert_eq!(name(current()).unwrap().as_str(), "main");
        assert_eq!(name(hermes::ThreadId(0)).unwrap().as_str(), "idle");
    }

    fn a_slot_with_no_thread_has_no_name_and_cannot_be_given_one() {
        let nobody = hermes::ThreadId(hermes_config::MAX_THREADS as u16 - 1);
        assert!(name(nobody).is_none());
        assert!(!set_name(nobody, "x"));
        assert!(name(hermes::ThreadId(u16::MAX)).is_none());
    }

    fn restarting_a_thread_takes_its_name_from_the_declaration_again() {
        P5.run(|| {
            set_name(current(), "changed");
        });
        P5.join();
        P5.run(|| {
            assert_eq!(name(current()).unwrap().as_str(), "THREAD");
        });
        P5.join();
    }

    fn a_thread_knows_where_its_stack_is() {
        static AT: AtomicU32 = AtomicU32::new(0);
        P5.run(|| {
            let info = stack_info(current()).unwrap();
            assert_eq!(info.size, WORKER_STACK);
            let here = 0u8;
            let here = core::ptr::from_ref(&here) as usize;
            assert!(info.start <= here && here < info.start + info.size, "{here:x} isn't in {info:x?}");
            AT.store(1, SeqCst);
        });
        P5.join();
        assert_eq!(AT.load(SeqCst), 1);
        assert_eq!(stack_info(current()).unwrap().size, hermes_config::MAIN_STACK_SIZE as usize);
    }

    fn the_stack_used_goes_up_with_use_and_is_forgotten_on_a_restart() {
        static BEFORE: AtomicU32 = AtomicU32::new(0);
        static AFTER: AtomicU32 = AtomicU32::new(0);
        P5.run(|| {
            let id = current();
            BEFORE.store(stack_unused(id).unwrap() as u32, SeqCst);
            use_stack::<2048>();
            AFTER.store(stack_unused(id).unwrap() as u32, SeqCst);
        });
        P5.join();
        let (before, after) = (BEFORE.load(SeqCst) as usize, AFTER.load(SeqCst) as usize);
        assert!(before > WORKER_STACK - 2048, "{before} left of {WORKER_STACK} before doing anything");
        // Measured from where it had got to by then, some of which the call goes over again.
        assert!(after <= WORKER_STACK - 2048 && after < before - 1024, "{before} then {after}");
        // It's asked from the outside as well, after the thread has gone, and comes to the same.
        assert_eq!(stack_unused(P5.thread.id().unwrap()), Some(after));
        // A new thread on the same stack starts from nothing, not from the last one's high-water mark.
        P5.run(|| BEFORE.store(stack_unused(current()).unwrap() as u32, SeqCst));
        P5.join();
        assert!(BEFORE.load(SeqCst) as usize > WORKER_STACK - 2048);
    }

    fn a_thread_blocked_uses_no_cpu_and_a_thread_on_it_does() {
        static GO: Semaphore = Semaphore::new(0, 1);
        P5.run(|| {
            GO.take(Timeout::Forever).unwrap();
        });
        let id = P5.thread.id().unwrap();
        let before = runtime_stats(id).unwrap();
        assert_eq!(before.current, 0, "it isn't on the CPU");
        assert_eq!(before.stints, 1);
        sleep(5);
        let after = runtime_stats(id).unwrap();
        assert_eq!(before, after, "nothing's changed while it was blocked");
        GO.give();
        P5.join();

        // The asker is on the CPU now, and what it's been doing shows up.
        let me = current();
        let first = runtime_stats(me).unwrap();
        // The counter on a simulator is only moved by things happening, so this goes through some.
        let mut second = runtime_stats(me).unwrap();
        for _ in 0..1000 {
            if second.total > first.total {
                break;
            }
            sleep(1);
            second = runtime_stats(me).unwrap();
        }
        assert!(second.total > first.total, "{first:?} then {second:?}");
    }

    fn each_time_on_the_cpu_is_counted_and_they_add_up() {
        const HANDOFFS: u32 = 25;
        static GO: Semaphore = Semaphore::new(0, 1);
        P5.run(|| {
            for _ in 0..HANDOFFS {
                GO.take(Timeout::Forever).unwrap();
            }
            // Once more, to be left blocked rather than finished.
            GO.take(Timeout::Forever).unwrap();
        });
        for _ in 0..HANDOFFS {
            GO.give();
        }
        let id = P5.thread.id().unwrap();
        let usage = runtime_stats(id).unwrap();
        assert_eq!(usage.stints, HANDOFFS + 1, "being started and then each give");
        assert_eq!(usage.current, 0);
        assert!(usage.longest <= usage.total);
        assert!(usage.average <= usage.longest);
        assert_eq!(usage.average, usage.total / u64::from(usage.stints));
        let all = runtime_stats_all();
        assert!(all.total >= usage.total && all.stints > usage.stints, "{all:?} and {usage:?}");
        GO.give();
        P5.join();
    }

    fn a_new_thread_on_a_slot_starts_its_count_again() {
        P5.run(|| {});
        P5.join();
        P5.run(|| {
            let usage = runtime_stats(current()).unwrap();
            assert_eq!(usage.stints, 1, "this one, and not the one before");
        });
        P5.join();
    }

    fn each_thread_has_its_own_value_made_the_first_time_it_looks() {
        static MADE: AtomicU32 = AtomicU32::new(0);
        static LOCAL: ThreadLocal<Cell<u32>> = ThreadLocal::new(|| {
            MADE.fetch_add(1, SeqCst);
            Cell::new(100)
        });
        static GO: Semaphore = Semaphore::new(0, 2);
        LOCAL.with(|value| value.set(1));
        assert_eq!(MADE.load(SeqCst), 1);
        P5.run(|| {
            LOCAL.with(|value| {
                assert_eq!(value.get(), 100, "not main's");
                value.set(5);
            });
            GO.take(Timeout::Forever).unwrap();
            LOCAL.with(|value| assert_eq!(value.get(), 5, "kept across being switched away"));
        });
        P6.run(|| {
            LOCAL.with(|value| {
                assert_eq!(value.get(), 100, "not P5's");
                value.set(6);
            });
            GO.take(Timeout::Forever).unwrap();
            LOCAL.with(|value| assert_eq!(value.get(), 6));
        });
        assert_eq!(MADE.load(SeqCst), 3);
        LOCAL.with(|value| assert_eq!(value.get(), 1, "and main's is its own"));
        GO.give();
        GO.give();
        P5.join();
        P6.join();
        assert_eq!(MADE.load(SeqCst), 3, "only ever the first time for each");
    }

    fn a_thread_on_a_reused_slot_starts_with_a_new_value() {
        static LOCAL: ThreadLocal<Cell<u32>> = ThreadLocal::new(|| Cell::new(0));
        // Goes round all the slots, so that some come back, with each thread looking at what's there.
        for _ in 0..hermes_config::MAX_THREADS * 3 {
            let worker = dynamic::spawn(4096, 5, || {
                LOCAL.with(|value| {
                    assert_eq!(value.get(), 0, "left over from what was in this slot before");
                    value.set(0xdead);
                });
            })
            .unwrap();
            assert_eq!(worker.join(), ThreadEnd::Exited(0));
        }
    }

    fn a_thread_from_the_heap_runs_its_closure_and_gives_everything_back() {
        // The first one's allocations can include what never goes back, such as first use of a table.
        let job = dynamic::spawn(4096, 5, || {}).unwrap();
        job.join();
        let before = hermes::mem::stats();
        for round in 0..hermes_config::MAX_THREADS * 3 {
            let captured = round + 1000;
            let worker = dynamic::spawn(4096, 5, move || VALUE.store(captured, SeqCst)).unwrap();
            assert_eq!(VALUE.load(SeqCst), captured, "more urgent than main, so it's run by now");
            assert_eq!(worker.join(), ThreadEnd::Exited(0));
        }
        let after = hermes::mem::stats();
        assert_eq!(before.allocated_bytes, after.allocated_bytes);
        assert_eq!(before.allocations, after.allocations);
    }

    fn a_thread_from_the_heap_can_wait_be_waited_for_and_has_its_stack() {
        static GO: Semaphore = Semaphore::new(0, 1);
        let worker = dynamic::spawn(2048, 5, || {
            let info = stack_info(current()).unwrap();
            assert_eq!(info.size, 2048);
            let here = 0u8;
            let here = core::ptr::from_ref(&here) as usize;
            assert!(info.start <= here && here < info.start + info.size);
            GO.take(Timeout::Forever).unwrap();
        })
        .unwrap();
        assert!(!worker.is_finished());
        let worker = match worker.join_timeout(2) {
            Err(worker) => worker,
            Ok(end) => panic!("it ended by itself with {end:?}"),
        };
        GO.give();
        assert_eq!(worker.join(), ThreadEnd::Exited(0));
    }

    fn what_cannot_be_done_is_refused_rather_than_panicking() {
        assert!(matches!(dynamic::spawn(16, 5, || {}), Err(SpawnError::Invalid)));
        assert!(matches!(dynamic::spawn(4096, u8::MAX, || {}), Err(SpawnError::Invalid)));
        assert!(matches!(dynamic::spawn(usize::MAX / 2, 5, || {}), Err(SpawnError::NoMemory | SpawnError::Invalid)));
    }

    fn with_every_slot_taken_a_spawn_says_so() {
        static GO: Semaphore = Semaphore::new(0, hermes_config::MAX_THREADS as u32);
        // Each gets its stack from a heap big enough on every board with this image, as it's 2 KiB each.
        let mut held = [const { None }; hermes_config::MAX_THREADS as usize];
        let mut count = 0;
        let refused = loop {
            match dynamic::spawn(1024, 5, || GO.take(Timeout::Forever).unwrap()) {
                Ok(worker) => {
                    held[count] = Some(worker);
                    count += 1;
                }
                Err(error) => break error,
            }
        };
        assert!(matches!(refused, SpawnError::NoSlot), "{refused:?} after {count}");
        for _ in 0..count {
            GO.give();
        }
        for worker in &mut held {
            if let Some(worker) = worker.take() {
                worker.join();
            }
        }
    }

    fn a_handle_dropped_is_tidied_up_by_a_later_spawn() {
        let job = dynamic::spawn(4096, 5, || {}).unwrap();
        job.join();
        let before = hermes::mem::stats().allocated_bytes;
        drop(dynamic::spawn(4096, 5, || {}).unwrap());
        assert!(hermes::mem::stats().allocated_bytes > before, "its stack is still there");
        let job = dynamic::spawn(4096, 5, || {}).unwrap();
        job.join();
        assert_eq!(hermes::mem::stats().allocated_bytes, before);
    }

    fn a_wait_that_would_never_end_is_refused() {
        static A: Mutex = Mutex::new();
        static B: Mutex = Mutex::new();
        static GOT_B: AtomicU32 = AtomicU32::new(0);
        A.lock(Timeout::Forever).unwrap();
        P5.run(|| {
            B.lock(Timeout::Forever).unwrap();
            // Main has A. This one waits for it, holding B.
            A.lock(Timeout::Forever).unwrap();
            GOT_B.store(1, SeqCst);
            A.unlock().unwrap();
            B.unlock().unwrap();
        });
        assert!(matches!(B.lock(Timeout::NoWait), Err(MutexError::Wait(WaitError::WouldBlock))));
        assert!(matches!(B.lock(Timeout::Forever), Err(MutexError::Deadlock)));
        assert!(matches!(B.lock(Timeout::from_millis(1)), Err(MutexError::Deadlock)), "with a time limit it'd end, but not in success");
        assert_eq!(GOT_B.load(SeqCst), 0, "and it's cost the other thread nothing");
        A.unlock().unwrap();
        assert_eq!(GOT_B.load(SeqCst), 1);
        P5.join();
        B.lock(Timeout::NoWait).unwrap();
        B.unlock().unwrap();
    }

    fn a_long_cycle_is_seen_and_a_long_chain_is_not_mistaken_for_one() {
        static A: Mutex = Mutex::new();
        static B: Mutex = Mutex::new();
        static C: Mutex = Mutex::new();
        static D: Mutex = Mutex::new();
        A.lock(Timeout::Forever).unwrap();
        P5.run(|| {
            D.lock(Timeout::Forever).unwrap();
            B.lock(Timeout::Forever).unwrap();
            A.lock(Timeout::Forever).unwrap();
            A.unlock().unwrap();
            B.unlock().unwrap();
            D.unlock().unwrap();
            order(5);
        });
        P6.run(|| {
            C.lock(Timeout::Forever).unwrap();
            // Goes behind 5, who's waiting for A: a chain that doesn't come back here.
            D.lock(Timeout::Forever).unwrap();
            D.unlock().unwrap();
            C.unlock().unwrap();
            order(6);
        });
        // Main has inherited 5's priority by now, so 6 only gets to run by main waiting, for as long as
        // it takes to get as far as D.
        let six = P6.thread.id().unwrap().index();
        while !matches!(hermes::thread::info(six).unwrap().status, hermes::thread::ThreadStatus::Blocked) {
            sleep(1);
        }
        // Main has A. 5 waits for A, holding D and B. 6 waits for D, holding C. Any of those closes the loop.
        assert!(matches!(C.lock(Timeout::Forever), Err(MutexError::Deadlock)), "by way of 6 and 5");
        assert!(matches!(B.lock(Timeout::Forever), Err(MutexError::Deadlock)), "by way of 5");
        // A recursive hold isn't one.
        A.lock(Timeout::Forever).unwrap();
        A.unlock().unwrap();
        A.unlock().unwrap();
        assert_eq!(take_order(), 56);
        P5.join();
        P6.join();
    }

    fn objects_can_be_listed_by_kind_with_what_they_hold() {
        static QUEUE: MsgQueue<u32, 4> = MsgQueue::new();
        static SEM: Semaphore = Semaphore::new(2, 5);
        static LOCK: Mutex = Mutex::new();
        obj_core::register("queue", &QUEUE).unwrap();
        obj_core::register("sem", &SEM).unwrap();
        obj_core::register("lock", &LOCK).unwrap();
        assert_eq!(obj_core::register("again", &SEM), Err(ObjError::Wrong));
        QUEUE.put(1, Timeout::NoWait).unwrap();
        QUEUE.put(2, Timeout::NoWait).unwrap();
        LOCK.lock(Timeout::NoWait).unwrap();

        let mut queues = 0;
        obj_core::for_each(Some(ObjKind::Queue), |entry| {
            queues += 1;
            assert_eq!(entry.name, "queue");
            assert_eq!((entry.stats.used, entry.stats.capacity), (2, Some(4)));
        });
        assert_eq!(queues, 1);

        let mut names = 0;
        obj_core::for_each(None, |entry| {
            names += 1;
            match entry.kind {
                ObjKind::Semaphore => assert_eq!(entry.stats.used, 2),
                ObjKind::Mutex => assert_eq!((entry.stats.used, entry.stats.capacity), (1, Some(1))),
                ObjKind::Queue => {}
                other => panic!("nothing of kind {other:?} was registered"),
            }
        });
        assert_eq!(names, 3);
        LOCK.unlock().unwrap();
        obj_core::for_each(Some(ObjKind::Mutex), |entry| assert_eq!(entry.stats.used, 0));
        obj_core::unregister(&SEM).unwrap();
        obj_core::unregister(&LOCK).unwrap();
        obj_core::unregister(&QUEUE).unwrap();
        assert_eq!(obj_core::unregister(&QUEUE), Err(ObjError::Wrong));
        obj_core::for_each(None, |entry| panic!("{} is still there", entry.name));
    }

    fn a_thread_and_a_pool_report_too_and_the_list_has_a_limit() {
        static SLAB: hermes::sync::MemSlab<u32, 3> = hermes::sync::MemSlab::new();
        hermes::mem_blocks!(static BLOCKS: block = 16, count = 4);
        static ONE: Semaphore = Semaphore::new(0, 1);
        static TWO: Semaphore = Semaphore::new(0, 1);
        P7.run(|| use_stack::<2048>());
        P7.join();
        obj_core::register("thread", P7.thread).unwrap();
        obj_core::register("slab", &SLAB).unwrap();
        obj_core::register("blocks", &BLOCKS).unwrap();
        obj_core::register("one", &ONE).unwrap();
        assert_eq!(obj_core::register("two", &TWO), Err(ObjError::Full));
        let boxed = SLAB.alloc(1, Timeout::NoWait).unwrap();
        let run = BLOCKS.alloc_contiguous(3).unwrap();
        drop(run);
        obj_core::for_each(Some(ObjKind::Thread), |entry| {
            assert_eq!(entry.stats.capacity, Some(WORKER_STACK));
            assert!(entry.stats.used >= 2048, "{:?}", entry.stats);
            assert!(entry.stats.cycles.is_some());
        });
        obj_core::for_each(Some(ObjKind::Slab), |entry| {
            assert_eq!((entry.stats.used, entry.stats.capacity), (1, Some(3)));
        });
        obj_core::for_each(Some(ObjKind::MemBlocks), |entry| {
            assert_eq!((entry.stats.used, entry.stats.capacity, entry.stats.peak), (0, Some(4), Some(3)));
        });
        drop(boxed);
        obj_core::unregister(P7.thread).unwrap();
        obj_core::unregister(&SLAB).unwrap();
        obj_core::unregister(&BLOCKS).unwrap();
        obj_core::unregister(&ONE).unwrap();
    }
}

hermes::ktest_main!("thread_info");
