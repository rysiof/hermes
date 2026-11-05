//! What's left of synchronization with no threads: main and interrupt handlers.
//!
//! Each blocking call has only an interrupt that can end its wait. Barriers, condition variables,
//! read-write locks and mutexes have no place here, and aren't compiled in.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicU32, AtomicUsize, Ordering::SeqCst};
#[cfg(not(target_has_atomic = "ptr"))]
use hermes_arch_api::atomic::*;
use hermes::irq;
use hermes::sync::{Event, Futex, FutexError, MemSlab, MsgQueue, Pipe, Queue, Semaphore, SpinLock, Stack, WaitError};
use hermes::time::{Timeout, millis_to_ticks, now};
use hermes::workq::{DelayableWork, run_pending};

static HANDLER: AtomicUsize = AtomicUsize::new(0);
// Not all these boards have a 64-bit atomic, and a test image doesn't run for long enough to care.
static DUE: AtomicU32 = AtomicU32::new(0);

fn nothing() {}

static WAKE_UP: DelayableWork = DelayableWork::new(nothing);

fn run_handler_when_due() {
    if now() as u32 >= DUE.load(SeqCst) && HANDLER.load(SeqCst) != 0 {
        // SAFETY: `while_waiting` put a `fn()` there.
        let handler: fn() = unsafe { core::mem::transmute(HANDLER.swap(0, SeqCst)) };
        handler();
    }
}

/// Runs `handler` in an interrupt that comes while `wait` is waiting. A soft interrupt raised
/// first would be over before the wait began, so that the wait would find what it wants on its
/// first look, and prove nothing. It takes a timer for one to arrive during it, and a timeout on
/// the wait would replace the alarm, so waits here are `Forever`: a wait that's never ended
/// hangs, and the runner calls that a failure.
fn while_waiting(handler: fn(), wait: impl FnOnce()) {
    let start = now();
    DUE.store((start + millis_to_ticks(2)) as u32, SeqCst);
    HANDLER.store(handler as usize, SeqCst);
    irq::set_test_hook(Some(run_handler_when_due));
    WAKE_UP.schedule(2);
    wait();
    irq::set_test_hook(None);
    assert!(now() - start >= millis_to_ticks(2), "it didn't wait");
    assert_eq!(HANDLER.load(SeqCst), 0, "it ended before the interrupt came");
    run_pending();
}

static SPIN: SpinLock<u32> = SpinLock::new(0);
static SPIN_ISR_RAN: AtomicU32 = AtomicU32::new(0);

fn spin_isr() {
    *SPIN.lock() += 1;
    SPIN_ISR_RAN.fetch_add(1, SeqCst);
}

static SEMAPHORE: Semaphore = Semaphore::new(0, 1);

fn gives_semaphore() {
    SEMAPHORE.give();
}

static EVENT: Event = Event::new();

fn posts_event() {
    EVENT.post(0b101);
}

static FUTEX: Futex = Futex::new(0);

fn wakes_futex() {
    FUTEX.wake(1);
}

static QUEUE: MsgQueue<u32, 2> = MsgQueue::new();

fn puts_message() {
    QUEUE.put(55, Timeout::NoWait).unwrap();
}

fn gets_message() {
    assert_eq!(QUEUE.get(Timeout::NoWait), Ok(1));
}

static FIFO: Queue<u32, 2> = Queue::new();

fn pushes_on_fifo() {
    FIFO.push(66).unwrap();
}

static LIFO: Stack<u32, 2> = Stack::new();

fn pushes_on_lifo() {
    LIFO.push(77).unwrap();
}

static PIPE: Pipe<4> = Pipe::new();

fn writes_pipe() {
    assert_eq!(PIPE.write(b"ab", Timeout::NoWait), Ok(2));
}

fn reads_pipe() {
    let mut out = [0; 3];
    assert_eq!(PIPE.read(&mut out, Timeout::NoWait), Ok(3));
}

static SLAB: MemSlab<u32, 1> = MemSlab::new();
static HELD: SpinLock<Option<hermes::sync::SlabBox<u32, 1>>> = SpinLock::new(None);

fn frees_block() {
    *HELD.lock() = None;
}

fn assert_timed_out<T: core::fmt::Debug>(call: impl FnOnce(Timeout) -> Result<T, WaitError>) {
    let before = now();
    let result = call(Timeout::from_millis(5));
    assert!(matches!(result, Err(WaitError::TimedOut)), "{result:?}");
    assert!(now() - before >= millis_to_ticks(5));
}

hermes::ktest! {
    fn the_image_has_no_threads() {
        assert!(!cfg!(CONFIG_MULTITHREADING));
    }

    fn a_spinlock_keeps_its_interrupt_handler_out() {
        irq::connect(irq::SOFT_LINE, 1, spin_isr).unwrap();
        {
            let before = SPIN_ISR_RAN.load(SeqCst);
            {
                let mut value = SPIN.lock();
                *value = 10;
                irq::raise_soft();
                for _ in 0..20_000 {
                    core::hint::black_box(now());
                }
                assert_eq!(SPIN_ISR_RAN.load(SeqCst), before);
            }
            let deadline = now() + millis_to_ticks(5000);
            while SPIN_ISR_RAN.load(SeqCst) == before {
                assert!(now() < deadline);
            }
            assert_eq!(*SPIN.lock(), 11);
        }
        irq::disconnect(irq::SOFT_LINE);
    }

    // verifies: HRM-SEM-004
    fn a_semaphore_waits_for_an_interrupt_handler_to_give() {
        while_waiting(gives_semaphore, || {
            assert_eq!(SEMAPHORE.take(Timeout::Forever), Ok(()));
        });
    }

    fn an_event_waits_for_an_interrupt_handler_to_post() {
        EVENT.clear(u32::MAX);
        while_waiting(posts_event, || {
            assert_eq!(EVENT.wait_all(0b101, Timeout::Forever), Ok(0b101));
        });
        assert_eq!(EVENT.take_any(0b001, Timeout::NoWait), Ok(0b001));
        assert_eq!(EVENT.bits(), 0b100);
        EVENT.clear(u32::MAX);
        assert_eq!(EVENT.wait_any(1, Timeout::NoWait), Err(WaitError::WouldBlock));
        assert_timed_out(|timeout| EVENT.wait_all(1, timeout));
    }

    fn a_futex_waits_for_an_interrupt_handler_to_wake_it() {
        while_waiting(wakes_futex, || {
            assert_eq!(FUTEX.wait(0, Timeout::Forever), Ok(()));
        });
        FUTEX.word().store(1, SeqCst);
        assert_eq!(FUTEX.wait(0, Timeout::NoWait), Err(FutexError::ValueChanged));
        FUTEX.word().store(0, SeqCst);
        let before = now();
        assert_eq!(FUTEX.wait(0, Timeout::from_millis(5)), Err(FutexError::Wait(WaitError::TimedOut)));
        assert!(now() - before >= millis_to_ticks(5));
    }

    fn a_message_queue_waits_for_an_interrupt_handler() {
        while_waiting(puts_message, || {
            assert_eq!(QUEUE.get(Timeout::Forever), Ok(55));
        });
        QUEUE.put(1, Timeout::NoWait).unwrap();
        QUEUE.put(2, Timeout::NoWait).unwrap();
        assert_eq!(QUEUE.put(3, Timeout::NoWait), Err(WaitError::WouldBlock));
        assert_timed_out(|timeout| QUEUE.put(3, timeout));
        // A full queue, and an interrupt handler making room.
        while_waiting(gets_message, || {
            assert_eq!(QUEUE.put(3, Timeout::Forever), Ok(()));
        });
        assert_eq!(QUEUE.get(Timeout::NoWait), Ok(2));
        assert_eq!(QUEUE.get(Timeout::NoWait), Ok(3));
        assert_timed_out(|timeout| QUEUE.get(timeout));
    }

    fn queues_and_stacks_wait_for_an_interrupt_handler() {
        while_waiting(pushes_on_fifo, || {
            assert_eq!(FIFO.pop(Timeout::Forever), Ok(66));
        });
        while_waiting(pushes_on_lifo, || {
            assert_eq!(LIFO.pop(Timeout::Forever), Ok(77));
        });
        assert_timed_out(|timeout| FIFO.pop(timeout));
        assert_timed_out(|timeout| LIFO.pop(timeout));
    }

    fn a_pipe_waits_for_an_interrupt_handler() {
        let mut out = [0; 4];
        while_waiting(writes_pipe, || {
            assert_eq!(PIPE.read(&mut out, Timeout::Forever), Ok(2));
        });
        assert_eq!(&out[..2], b"ab");
        assert_timed_out(|timeout| PIPE.read(&mut out, timeout));
        // Too much to fit, until the interrupt handler takes some.
        assert_eq!(PIPE.write(b"1234", Timeout::NoWait), Ok(4));
        while_waiting(reads_pipe, || {
            assert_eq!(PIPE.write(b"567", Timeout::Forever), Ok(3));
        });
        assert_eq!(PIPE.read(&mut out, Timeout::NoWait), Ok(4));
        assert_eq!(&out, b"4567");
        assert_eq!(PIPE.write(b"abcde", Timeout::from_millis(2)), Ok(4), "as much as it could");
        PIPE.reset();
        assert_eq!(PIPE.len(), 0);
    }

    fn a_slab_waits_for_an_interrupt_handler_to_free_a_block() {
        *HELD.lock() = Some(SLAB.alloc(1, Timeout::NoWait).unwrap());
        assert!(SLAB.alloc(2, Timeout::NoWait).is_err());
        let before = now();
        assert!(SLAB.alloc(2, Timeout::from_millis(5)).is_err());
        assert!(now() - before >= millis_to_ticks(5));
        while_waiting(frees_block, || {
            let block = SLAB.alloc(2, Timeout::Forever).unwrap();
            assert_eq!(*block, 2);
        });
        assert_eq!(SLAB.available(), 1);
    }
}

hermes::ktest_main!("sync_single");
