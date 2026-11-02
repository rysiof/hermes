//! Fifo, Lifo and block pools, with threads really waiting and handlers really handing things over. Workers
//! above main's priority run the moment they're able, so what's happened by the time main gets back is
//! certain however loaded the host is.
#![no_std]
#![no_main]

#[macro_use]
mod common;

use common::{in_interrupt, order, take_order, until};
use core::sync::atomic::{AtomicU32, Ordering::SeqCst};
use hermes::notify::Notify;
use hermes::poll::{PollEvent, poll};
use hermes::sync::{Fifo, Item, ItemCell, Lifo, Semaphore, WaitError};
use hermes::time::Timeout;

workers!(P5 5, P6 6, P7 7);

macro_rules! items {
    ($($name:ident = $value:expr),+) => { $(static $name: ItemCell<u32> = ItemCell::new($value);)+ };
}

fn item(cell: &'static ItemCell<u32>) -> &'static mut Item<u32> {
    cell.take().expect("each of these is only taken once")
}

static GOT: AtomicU32 = AtomicU32::new(0);

hermes::ktest! {
    fn an_item_can_only_be_taken_from_its_cell_once() {
        items!(ONE = 1);
        assert_eq!(ONE.take().unwrap().value, 1);
        assert!(ONE.take().is_none());
    }

    fn a_fifo_gives_back_the_oldest_and_can_be_emptied_and_used_again() {
        items!(A = 1, B = 2, C = 3);
        static QUEUE: Fifo<u32> = Fifo::new();
        assert!(QUEUE.is_empty());
        let (a, b) = (item(&A), item(&B));
        QUEUE.put(a);
        QUEUE.put(b);
        assert_eq!(QUEUE.len(), 2);
        assert_eq!(QUEUE.peek(|value| *value), Some(1));
        let a = QUEUE.get(Timeout::NoWait).unwrap();
        assert_eq!(a.value, 1);
        let b = QUEUE.get(Timeout::NoWait).unwrap();
        assert_eq!(b.value, 2);
        assert!(matches!(QUEUE.get(Timeout::NoWait), Err(WaitError::WouldBlock)));
        // Empty again, so the tail mustn't be left pointing at something that's gone.
        QUEUE.put(b);
        QUEUE.put(item(&C));
        QUEUE.put(a);
        let order: [u32; 3] = core::array::from_fn(|_| QUEUE.get(Timeout::NoWait).unwrap().value);
        assert_eq!(order, [2, 3, 1]);
        assert_eq!(QUEUE.len(), 0);
    }

    fn a_lifo_gives_back_the_newest() {
        items!(A = 1, B = 2, C = 3);
        static STACK: Lifo<u32> = Lifo::new();
        STACK.put(item(&A));
        STACK.put(item(&B));
        STACK.put(item(&C));
        assert_eq!(STACK.len(), 3);
        assert_eq!(STACK.peek(|value| *value), Some(3));
        let order: [u32; 3] = core::array::from_fn(|_| STACK.get(Timeout::NoWait).unwrap().value);
        assert_eq!(order, [3, 2, 1]);
        assert!(STACK.is_empty());
    }

    fn a_value_put_in_an_item_comes_out_as_it_went_in() {
        static ONE: ItemCell<[u8; 3]> = ItemCell::new([0; 3]);
        static QUEUE: Fifo<[u8; 3]> = Fifo::new();
        let cell = ONE.take().unwrap();
        cell.value = [7, 8, 9];
        QUEUE.put(cell);
        assert_eq!(QUEUE.get(Timeout::NoWait).unwrap().value, [7, 8, 9]);
    }

    fn a_blocked_reader_gets_the_item_directly_most_urgent_first() {
        items!(A = 10, B = 20);
        static QUEUE: Fifo<u32> = Fifo::new();
        P7.run(|| {
            GOT.store(QUEUE.get(Timeout::Forever).unwrap().value + 1, SeqCst);
            order(7);
        });
        P5.run(|| {
            GOT.store(QUEUE.get(Timeout::Forever).unwrap().value + 2, SeqCst);
            order(5);
        });
        QUEUE.put(item(&A));
        assert_eq!(GOT.load(SeqCst), 12, "the more urgent one came second and went first");
        assert_eq!(take_order(), 5);
        assert!(QUEUE.is_empty(), "handed over, not left on the list");
        QUEUE.put(item(&B));
        assert_eq!(GOT.load(SeqCst), 21);
        assert_eq!(take_order(), 7);
        P5.join();
        P7.join();
    }

    fn a_wait_that_runs_out_leaves_nothing_behind() {
        items!(A = 5);
        static QUEUE: Fifo<u32> = Fifo::new();
        assert!(matches!(QUEUE.get(Timeout::from_millis(2)), Err(WaitError::TimedOut)));
        // If it were still listed, this would be handed to a thread that's stopped waiting.
        QUEUE.put(item(&A));
        assert_eq!(QUEUE.get(Timeout::NoWait).unwrap().value, 5);
    }

    fn a_handler_can_put_and_wake_a_thread() {
        items!(A = 33);
        static QUEUE: Lifo<u32> = Lifo::new();
        P5.run(|| GOT.store(QUEUE.get(Timeout::Forever).unwrap().value, SeqCst));
        GOT.store(0, SeqCst);
        in_interrupt(|| QUEUE.put(item(&A)));
        until(|| GOT.load(SeqCst) == 33);
        P5.join();
    }

    fn cancelling_a_wait_makes_only_the_first_give_up() {
        items!(A = 44);
        static QUEUE: Fifo<u32> = Fifo::new();
        P5.run(|| {
            assert!(matches!(QUEUE.get(Timeout::Forever), Err(WaitError::WouldBlock)));
            order(5);
        });
        P6.run(|| {
            assert_eq!(QUEUE.get(Timeout::Forever).unwrap().value, 44);
            order(6);
        });
        QUEUE.cancel_wait();
        assert_eq!(take_order(), 5);
        assert!(!P6.is_finished());
        QUEUE.put(item(&A));
        assert_eq!(take_order(), 6);
        P5.join();
        P6.join();
        // With nobody waiting there's nothing to cancel, and nothing's left over to surprise the next one.
        QUEUE.cancel_wait();
        assert!(matches!(QUEUE.get(Timeout::NoWait), Err(WaitError::WouldBlock)));
    }

    fn a_fifo_can_be_polled() {
        items!(A = 1);
        static QUEUE: Fifo<u32> = Fifo::new();
        let mut events = [PollEvent::queue(&QUEUE)];
        assert!(poll(&mut events, Timeout::NoWait).is_err());
        P5.run(|| {
            let mut events = [PollEvent::queue(&QUEUE)];
            poll(&mut events, Timeout::Forever).unwrap();
            assert!(events[0].is_ready());
            GOT.store(QUEUE.get(Timeout::NoWait).unwrap().value + 100, SeqCst);
        });
        GOT.store(0, SeqCst);
        QUEUE.put(item(&A));
        until(|| GOT.load(SeqCst) == 101);
        P5.join();
    }

    fn items_go_round_between_threads_and_a_handler_with_none_lost() {
        const ITEMS: usize = 8;
        const ROUNDS: u32 = 2000;
        static POOL: [ItemCell<u32>; ITEMS] = [const { ItemCell::new(0) }; ITEMS];
        static TO_WORKER: Fifo<u32> = Fifo::new();
        static BACK: Lifo<u32> = Lifo::new();
        static SUM: AtomicU32 = AtomicU32::new(0);
        fn in_handler() {
            if let Ok(item) = TO_WORKER.get(Timeout::NoWait) {
                BACK.put(item);
            }
        }
        for cell in &POOL {
            BACK.put(cell.take().unwrap());
        }
        P5.run(|| {
            for _ in 0..ROUNDS {
                let item = TO_WORKER.get(Timeout::Forever).unwrap();
                SUM.fetch_add(item.value, SeqCst);
                BACK.put(item);
            }
        });
        let mut expected = 0;
        for round in 0..ROUNDS {
            let item = BACK.get(Timeout::Forever).unwrap();
            item.value = round;
            expected += round;
            TO_WORKER.put(item);
        }
        P5.join();
        assert_eq!(SUM.load(SeqCst), expected);
        in_interrupt(in_handler);
        assert_eq!(BACK.len() + TO_WORKER.len(), ITEMS, "nothing lost");
    }

    fn a_pool_gives_out_runs_that_do_not_overlap_and_takes_them_back_when_dropped() {
        hermes::mem_blocks!(static POOL: block = 32, count = 40);
        let mut one = POOL.alloc_contiguous(3).unwrap();
        let mut two = POOL.alloc_contiguous(35).unwrap();
        assert_eq!(one.as_ptr() as usize % 16, 0);
        assert_eq!(one.as_mut_slice().len(), 96);
        assert_eq!(two.as_mut_slice().len(), 35 * 32);
        one.as_mut_slice().fill(0x11);
        two.as_mut_slice().fill(0x22);
        assert!(one.as_mut_slice().iter().all(|b| *b == 0x11));
        assert!(two.as_mut_slice().iter().all(|b| *b == 0x22));
        let stats = POOL.stats();
        assert_eq!((stats.allocated, stats.free, stats.peak), (38, 2, 38));
        assert!(POOL.alloc_contiguous(3).is_err());
        drop(one);
        assert_eq!(POOL.stats().allocated, 35);
        assert_eq!(POOL.alloc_contiguous(3).unwrap().start(), 0);
        drop(two);
        let stats = POOL.stats();
        assert_eq!((stats.allocated, stats.peak), (0, 38));
    }

    fn a_pool_can_claim_particular_blocks_and_hand_out_scattered_ones() {
        hermes::mem_blocks!(static POOL: block = 16, count = 8);
        let middle = POOL.get(2, 2).unwrap();
        assert!(POOL.get(3, 1).is_err());
        assert!(!POOL.is_free(1, 2).unwrap());
        assert!(POOL.is_free(4, 4).unwrap());
        let mut scattered = [const { None }; 3];
        POOL.alloc_scattered(&mut scattered).unwrap();
        let starts = scattered.each_ref().map(|run| run.as_ref().unwrap().start());
        assert_eq!(starts, [0, 1, 4]);
        drop(scattered);
        drop(middle);
        assert_eq!(POOL.stats().allocated, 0);
        // Too many at once takes nothing.
        let mut too_many = [const { None }; 9];
        assert!(POOL.alloc_scattered(&mut too_many).is_err());
        assert!(too_many.iter().all(|run| run.is_none()));
        assert_eq!(POOL.stats().allocated, 0);
    }

    fn a_notify_only_counts_the_first_time_until_started_again() {
        static SPIN: Notify = Notify::spin();
        SPIN.start();
        assert_eq!(SPIN.result(), None);
        assert!(SPIN.finalize(3));
        assert!(!SPIN.finalize(4));
        assert_eq!(SPIN.result(), Some(3));
        SPIN.start();
        assert_eq!(SPIN.result(), None);
        assert!(SPIN.finalize(-5));
        assert_eq!(SPIN.result(), Some(-5));
    }

    fn a_notify_reaches_a_callback_a_semaphore_and_a_signal() {
        static HEARD: AtomicU32 = AtomicU32::new(0);
        static BY_CALL: Notify = Notify::callback(|_, result| HEARD.store(result as u32, SeqCst));
        BY_CALL.start();
        in_interrupt(|| {
            BY_CALL.finalize(9);
        });
        assert_eq!(HEARD.load(SeqCst), 9);

        static SEM: Semaphore = Semaphore::new(0, 1);
        static BY_SEM: Notify = Notify::semaphore(&SEM);
        BY_SEM.start();
        P5.run(|| {
            SEM.take(Timeout::Forever).unwrap();
            order(5);
        });
        BY_SEM.finalize(1);
        assert_eq!(take_order(), 5);
        P5.join();

        static SIGNAL: hermes::poll::PollSignal = hermes::poll::PollSignal::new();
        static BY_SIGNAL: Notify = Notify::signal(&SIGNAL);
        BY_SIGNAL.start();
        BY_SIGNAL.finalize(77);
        assert_eq!(SIGNAL.check(), Some(77));
    }
}

hermes::ktest_main!("objects");
