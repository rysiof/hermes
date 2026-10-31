//! Logging from threads and interrupts, with queues, filters and overflow, read back from memory.
#![no_std]
#![no_main]

extern crate alloc;

use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::fmt::Write;
use core::sync::atomic::{AtomicU32, Ordering::SeqCst};
use hermes::log::{self, Backend, Body, Level, Threshold, memory};
use hermes::thread::sleep;
use hermes::{irq, log_debug, log_error, log_info, log_warn, time};
use hermes_kcore::log::queue::Queue;

hermes::log_module!(main_test, Debug);

mod narrow {
    hermes::log_module!(narrow, Warn);

    pub fn every_level(evaluated: &core::sync::atomic::AtomicU32) {
        use core::sync::atomic::Ordering::SeqCst;
        hermes::log_error!("narrow error {}", evaluated.fetch_add(1, SeqCst));
        hermes::log_warn!("narrow warn {}", evaluated.fetch_add(1, SeqCst));
        hermes::log_info!("narrow info {}", evaluated.fetch_add(1, SeqCst));
        hermes::log_debug!("narrow debug {}", evaluated.fetch_add(1, SeqCst));
    }
}

mod wide {
    hermes::log_module!(wide, Debug);

    pub fn hello() {
        hermes::log_info!("wide hello");
    }
}

#[derive(Debug, PartialEq, Eq, Clone)]
enum Message {
    Text {
        level: Level,
        module: String,
        message: String,
        thread: u16,
        isr: bool,
        ticks: u64,
        truncated: bool,
    },
    Dropped(u32),
}

/// Everything in memory, oldest first, once the queue has been written out.
fn read_all() -> Vec<Message> {
    assert!(log::flush());
    let mut buffer = [0; log::MAX_RECORD];
    let mut messages = Vec::new();
    while let Some(len) = memory::read(&mut buffer) {
        let record = log::decode(&buffer[..len]).unwrap();
        messages.push(match record.body {
            Body::Text { level, module, message } => Message::Text {
                level,
                module: module.to_string(),
                message: message.to_string(),
                thread: record.header.thread,
                isr: record.header.from_isr,
                ticks: record.header.ticks,
                truncated: record.truncated,
            },
            Body::Dropped { count } => Message::Dropped(count),
            Body::Dictionary { .. } => panic!("this image logs text"),
        });
    }
    messages
}

fn texts() -> Vec<String> {
    read_all()
        .into_iter()
        .map(|m| match m {
            Message::Text { message, .. } => message,
            Message::Dropped(count) => {
                let mut text = String::new();
                write!(text, "dropped {}", count).unwrap();
                text
            }
        })
        .collect()
}

fn start_clean() {
    log::flush();
    memory::clear();
}

/// Tick counts take a fixed space in a record once past this, which exact sums need.
fn past_small_timestamps() {
    while time::now() < 200 {
        sleep(1);
    }
}

hermes::ktest! {
    fn a_message_says_what_it_should() {
        start_clean();
        let before = time::now();
        let value = 42;
        log_info!("value is {} and {:#x}", value, 255u32);
        let after = time::now();
        let messages = read_all();
        assert_eq!(messages.len(), 1);
        let Message::Text { level, module, message, thread, isr, ticks, truncated } = &messages[0] else {
            panic!();
        };
        assert_eq!(*level, Level::Info);
        assert_eq!(module, "main_test");
        assert_eq!(message, "value is 42 and 0xff");
        assert_eq!(*thread, hermes::thread::current().0);
        assert!(!isr);
        assert!(!truncated);
        assert!(before <= *ticks && *ticks <= after, "{before} {ticks} {after}");
    }

    fn each_macro_has_its_level() {
        start_clean();
        log_error!("e");
        log_warn!("w");
        log_info!("i");
        log_debug!("d");
        let levels: Vec<Level> = read_all().iter().map(|m| match m {
            Message::Text { level, .. } => *level,
            Message::Dropped(_) => panic!(),
        }).collect();
        assert_eq!(levels, [Level::Error, Level::Warn, Level::Info, Level::Debug]);
    }

    fn the_log_thread_writes_messages_without_being_asked() {
        start_clean();
        let written = log::stats().written;
        log_info!("nobody flushes this");
        // Queued, and no more than that: this thread outranks the log thread, and hasn't blocked.
        assert_eq!(log::stats().written, written);
        assert!(read_without_flush().is_empty());
        for _ in 0..1000 {
            sleep(1);
            if !read_without_flush().is_empty() {
                return;
            }
        }
        panic!("the log thread never wrote the message");
    }

    fn a_module_starts_at_its_declared_level_and_filters_at_run_time() {
        start_clean();
        assert_eq!(log::level("narrow"), Some(Threshold::Warn));
        static EVALUATED: AtomicU32 = AtomicU32::new(0);
        narrow::every_level(&EVALUATED);
        // Those compiled out don't evaluate their arguments.
        assert_eq!(EVALUATED.load(SeqCst), 2);
        assert_eq!(texts(), ["narrow error 0", "narrow warn 1"]);

        assert_eq!(log::set_level("narrow", Threshold::Error), Some(Threshold::Error));
        assert_eq!(log::level("narrow"), Some(Threshold::Error));
        narrow::every_level(&EVALUATED);
        assert_eq!(EVALUATED.load(SeqCst), 3);
        assert_eq!(texts(), ["narrow error 2"]);

        assert_eq!(log::set_level("narrow", Threshold::Off), Some(Threshold::Off));
        narrow::every_level(&EVALUATED);
        assert_eq!(EVALUATED.load(SeqCst), 3);
        assert_eq!(texts(), [] as [&str; 0]);

        // Up to what it was declared with, and no further, as the rest isn't in the image.
        assert_eq!(log::set_level("narrow", Threshold::Debug), Some(Threshold::Warn));
        narrow::every_level(&EVALUATED);
        assert_eq!(EVALUATED.load(SeqCst), 5);
    }

    fn modules_are_filtered_separately() {
        start_clean();
        log::set_level("wide", Threshold::Off);
        wide::hello();
        log_info!("mine");
        assert_eq!(texts(), ["mine"]);
        log::set_level("wide", Threshold::Debug);
        wide::hello();
        assert_eq!(texts(), ["wide hello"]);
    }

    fn only_real_modules_can_be_named() {
        assert_eq!(log::set_level("no such module", Threshold::Debug), None);
        assert_eq!(log::level("no such module"), None);
        assert_eq!(log::set_level("", Threshold::Debug), None);
        let names: Vec<&str> = log::all_modules().map(|m| m.name()).collect();
        assert!(names.contains(&"narrow") && names.contains(&"wide") && names.contains(&"main_test"), "{names:?}");
        assert!(!names.contains(&""));
    }

    fn a_message_too_long_is_cut_and_says_so() {
        start_clean();
        let long = "x".repeat(500);
        log_info!("{}", long);
        let messages = read_all();
        let Message::Text { message, truncated, .. } = &messages[0] else {
            panic!();
        };
        assert!(*truncated);
        assert!(message.len() >= 64 && message.len() < 500, "{}", message.len());
        assert!(message.bytes().all(|b| b == b'x'));
    }

    fn overflow_is_counted_exactly_and_reported_where_it_happened() {
        past_small_timestamps();
        start_clean();
        // Main outranks the log thread and doesn't block, so nothing leaves the queue until the
        // flush. First byte, thread, two bytes of time, module name and its length, then the text.
        let text = "0123456789";
        let cost = Queue::<1>::cost(1 + 1 + 2 + 1 + "main_test".len() + text.len());
        let room = hermes_config::LOG_BUFFER_SIZE as usize / cost;
        let before = log::stats();
        const EXTRA: usize = 7;
        for _ in 0..room + EXTRA {
            log_info!("{}", text);
        }
        let after = log::stats();
        assert_eq!(after.accepted - before.accepted, room as u64);
        assert_eq!(after.dropped - before.dropped, EXTRA as u64);
        let messages = read_all();
        assert_eq!(messages.len(), room + 1);
        assert_eq!(messages[room], Message::Dropped(EXTRA as u32));
        assert!(messages[..room].iter().all(|m| matches!(m, Message::Text { message, .. } if message == text)));
        // Reported once, and what comes next goes in as usual.
        log_info!("afterwards");
        assert_eq!(texts(), ["afterwards"]);
    }

    fn a_gap_is_reported_in_its_place_when_messages_carry_on() {
        past_small_timestamps();
        start_clean();
        let text = "0123456789";
        let cost = Queue::<1>::cost(1 + 1 + 2 + 1 + "main_test".len() + text.len());
        let room = hermes_config::LOG_BUFFER_SIZE as usize / cost;
        for _ in 0..room + 3 {
            log_info!("{}", text);
        }
        // Make room by writing, then log before anyone reads the report: it can't overtake.
        assert!(log::process() > 0 || log::flush());
        log_info!("next");
        let all = texts();
        // Whichever of those two got there first, drops come before what came after them.
        let report = all.iter().position(|t| t == "dropped 3").unwrap();
        let next = all.iter().position(|t| t == "next").unwrap();
        assert!(report < next);
    }

    fn messages_stay_in_order_for_each_producer() {
        start_clean();
        SOFT_LOGGED.store(0, SeqCst);
        SOFT_SENT.store(0, SeqCst);
        PRODUCED.store(0, SeqCst);
        PRODUCER_A.start();
        PRODUCER_B.start();
        irq::connect(irq::SOFT_LINE, 1, on_soft_logs).unwrap();
        let mut next_interrupt = 0;
        while PRODUCED.load(SeqCst) < 2 {
            if SOFT_SENT.load(SeqCst) == next_interrupt && next_interrupt < PER_PRODUCER {
                next_interrupt += 1;
                SOFT_SENT.store(next_interrupt, SeqCst);
                irq::raise_soft();
            }
            // Nothing but the log thread needs this much time, but it does need some.
            sleep(1);
        }
        while next_interrupt < PER_PRODUCER {
            next_interrupt += 1;
            SOFT_SENT.store(next_interrupt, SeqCst);
            irq::raise_soft();
            sleep(1);
        }
        let deadline = time::now() + 5000;
        while SOFT_LOGGED.load(SeqCst) < PER_PRODUCER {
            assert!(time::now() < deadline);
            sleep(1);
        }
        irq::disconnect(irq::SOFT_LINE);
        PRODUCER_A.join();
        PRODUCER_B.join();

        let messages = read_all();
        let mut seen = [0u32; 3];
        for message in &messages {
            let Message::Text { message, isr, .. } = message else {
                panic!("dropped while pacing itself to the log thread: {messages:?}");
            };
            let (producer, sequence) = message.split_once(' ').unwrap();
            let index = match producer {
                "a" => 0,
                "b" => 1,
                "irq" => 2,
                other => panic!("{other}"),
            };
            assert_eq!(*isr, index == 2);
            assert_eq!(sequence.parse::<u32>().unwrap(), seen[index], "{producer} out of order");
            seen[index] += 1;
        }
        assert_eq!(seen, [PER_PRODUCER; 3]);
    }

    fn interrupts_can_log_while_the_queue_is_full() {
        past_small_timestamps();
        start_clean();
        let before = log::stats();
        for _ in 0..1000 {
            log_info!("fill it up");
        }
        let full = log::stats();
        assert!(full.dropped > before.dropped);
        SOFT_LOGGED.store(0, SeqCst);
        SOFT_SENT.store(0, SeqCst);
        irq::connect(irq::SOFT_LINE, 1, on_soft_logs).unwrap();
        irq::raise_soft();
        let deadline = time::now() + 5000;
        while SOFT_LOGGED.load(SeqCst) == 0 {
            assert!(time::now() < deadline);
            core::hint::spin_loop();
        }
        irq::disconnect(irq::SOFT_LINE);
        let after = log::stats();
        // Neither hung nor went missing: it's one more drop.
        assert_eq!(after.dropped + after.accepted, full.dropped + full.accepted + 1);
        start_clean();
    }

    fn flush_says_no_in_an_interrupt() {
        start_clean();
        irq::connect(irq::SOFT_LINE, 1, on_soft_flushes).unwrap();
        FLUSHED_IN_ISR.store(0, SeqCst);
        irq::raise_soft();
        let deadline = time::now() + 5000;
        while FLUSHED_IN_ISR.load(SeqCst) == 0 {
            assert!(time::now() < deadline);
            core::hint::spin_loop();
        }
        irq::disconnect(irq::SOFT_LINE);
        assert_eq!(FLUSHED_IN_ISR.load(SeqCst), 2);
    }

    fn a_backend_of_ones_own_gets_everything() {
        start_clean();
        own_backends();
        let before = COUNTING.0.load(SeqCst);
        log_info!("one");
        log_warn!("two");
        log::flush();
        assert_eq!(COUNTING.0.load(SeqCst) - before, 2);
        assert_eq!(texts(), ["one", "two"]);
    }

    fn there_is_room_for_only_so_many_backends() {
        // The table's four, with memory and the tests' own in there already, with no console.
        own_backends();
        static EXTRA: Counting = Counting(AtomicU32::new(0));
        assert!(log::add_backend(&EXTRA));
        assert!(!log::add_backend(&EXTRA));
    }

    fn a_slow_backend_holds_up_only_itself_and_records_do_not_overtake() {
        start_clean();
        own_backends();
        SLOW.0.store(0, SeqCst);
        SLOW.1.store(0, SeqCst);
        log_info!("slow");
        // The log thread gets as far as the backend, and stays there for a while.
        let deadline = time::now() + 5000;
        while SLOW.0.load(SeqCst) == 0 {
            assert!(time::now() < deadline);
            sleep(1);
        }
        // Meanwhile this goes in the queue at once, and doesn't wait.
        log_info!("after");
        // This thread outranks that one, so if it's finished then this call must have blocked.
        assert_eq!(SLOW.0.load(SeqCst), 1);
        // A flush can't take over: it has to wait for the record that's being written.
        log::flush();
        assert_eq!(SLOW.0.load(SeqCst), 11);
        // And it's only finished once the backend has saved what it was given.
        assert_eq!(SLOW.1.load(SeqCst), 1);
        assert_eq!(texts(), ["slow", "after"]);
    }

    fn memory_keeps_the_newest_when_it_runs_out() {
        start_clean();
        let before = memory::totals();
        for i in 0..2000 {
            // Spaced out so that the queue never overflows.
            log_info!("{}", i);
            if i % 8 == 0 {
                log::flush();
            }
        }
        log::flush();
        let totals = memory::totals();
        assert!(totals.evicted > before.evicted);
        assert_eq!(totals.accepted - before.accepted, 2000);
        let all = texts();
        assert_eq!(all.last().unwrap(), "1999");
        let first: usize = all[0].parse().unwrap();
        assert_eq!(all.len(), 2000 - first);
        for (i, text) in all.iter().enumerate() {
            assert_eq!(text.parse::<usize>().unwrap(), first + i);
        }
    }

    fn the_numbers_add_up_at_the_end() {
        log::flush();
        let stats = log::stats();
        assert_eq!(stats.user_limited, 0);
        assert!(!stats.panicked);
        // Everything accepted was written, and each write's either a message or a report.
        assert!(stats.written >= stats.accepted);
    }
}

const PER_PRODUCER: u32 = 30;
static PRODUCED: AtomicU32 = AtomicU32::new(0);
static SOFT_SENT: AtomicU32 = AtomicU32::new(0);
static SOFT_LOGGED: AtomicU32 = AtomicU32::new(0);
static FLUSHED_IN_ISR: AtomicU32 = AtomicU32::new(0);

fn read_without_flush() -> Vec<u32> {
    let mut buffer = [0; log::MAX_RECORD];
    let mut lengths = Vec::new();
    while let Some(len) = memory::read(&mut buffer) {
        lengths.push(len as u32);
    }
    lengths
}

fn on_soft_logs() {
    let sequence = SOFT_LOGGED.load(SeqCst);
    log_info!("irq {}", sequence);
    SOFT_LOGGED.store(sequence + 1, SeqCst);
}

fn on_soft_flushes() {
    FLUSHED_IN_ISR.store(if log::flush() { 1 } else { 2 }, SeqCst);
}

fn produce_a() {
    for i in 0..PER_PRODUCER {
        log_info!("a {}", i);
        sleep(1);
    }
    PRODUCED.fetch_add(1, SeqCst);
}

fn produce_b() {
    for i in 0..PER_PRODUCER {
        log_info!("b {}", i);
        sleep(1);
    }
    PRODUCED.fetch_add(1, SeqCst);
}

hermes::thread!(PRODUCER_A, stack = 8192, priority = 10, produce_a);
hermes::thread!(PRODUCER_B, stack = 8192, priority = 11, produce_b);

struct Counting(AtomicU32);

impl Backend for Counting {
    fn write(&self, _record: &[u8]) {
        self.0.fetch_add(1, SeqCst);
    }
}

static COUNTING: Counting = Counting(AtomicU32::new(0));

const SLOW_MS: u64 = 50;

/// Takes its time over one message, as a backend might over a disk. Counts in digits: tens for
/// finishing a message, and units for starting one.
struct Slow(AtomicU32, AtomicU32);

impl Backend for Slow {
    fn write(&self, record: &[u8]) {
        let Ok(record) = log::decode(record) else {
            return;
        };
        match record.body {
            Body::Text { message: "slow", .. } => {
                self.0.fetch_add(1, SeqCst);
                sleep(SLOW_MS);
                self.0.fetch_add(10, SeqCst);
            }
            // If the other had been taken over, this would be counted before it had finished.
            Body::Text { message: "after", .. } => assert_eq!(self.0.load(SeqCst), 11),
            _ => {}
        }
    }

    fn safe_when_masked(&self) -> bool {
        false
    }

    /// Saving is slow too, once there's something to save.
    fn flush(&self) {
        if self.0.load(SeqCst) == 11 && self.1.load(SeqCst) == 0 {
            sleep(SLOW_MS);
            self.1.store(1, SeqCst);
        }
    }
}

static SLOW: Slow = Slow(AtomicU32::new(0), AtomicU32::new(0));

fn own_backends() {
    static ADDED: AtomicU32 = AtomicU32::new(0);
    if ADDED.swap(1, SeqCst) == 0 {
        assert!(log::add_backend(&COUNTING));
        assert!(log::add_backend(&SLOW));
    }
}

hermes::ktest_main!("logging");
