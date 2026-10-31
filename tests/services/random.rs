//! The kernel's source of random numbers, with or without threads.
//!
//! The order the cases run in isn't known, and each of them leaves the generator seeded, so only one
//! looks at what happens the first time, and it comes first by being done from the entry point.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicU32, Ordering::SeqCst};
use hermes::irq;
use hermes::random::{self, SeedQuality};
use hermes::time::{Timeout, millis_to_ticks};
use hermes::{sync::Semaphore, test};

static SEEDED_WITH: AtomicU32 = AtomicU32::new(0);

fn fixed_source(out: &mut [u8]) -> usize {
    SEEDED_WITH.fetch_add(1, SeqCst);
    let count = out.len().min(8);
    out[..count].copy_from_slice(&[0x5a; 8][..count]);
    count
}

fn empty_source(_: &mut [u8]) -> usize {
    SEEDED_WITH.fetch_add(1, SeqCst);
    0
}

fn entry() {
    test::begin("random", 7);

    test::case("the_first_use_takes_the_clock_with_nothing_else_there", || {
        assert_eq!(random::seed_quality(), SeedQuality::NotSeeded);
        let first = random::u32();
        assert_eq!(random::seed_quality(), SeedQuality::Clock);
        assert_ne!(first, random::u32());
    });

    test::case("a_source_that_has_nothing_leaves_the_clock", || {
        random::set_seed_source(empty_source);
        // The clock's seed goes, as that's what setting a source is for.
        assert_eq!(random::seed_quality(), SeedQuality::NotSeeded);
        SEEDED_WITH.store(0, SeqCst);
        random::u32();
        assert_eq!(SEEDED_WITH.load(SeqCst), 1);
        assert_eq!(random::seed_quality(), SeedQuality::Clock);
    });

    test::case("a_source_is_asked_and_gives_the_same_numbers_for_the_same_seed", || {
        random::set_seed_source(fixed_source);
        SEEDED_WITH.store(0, SeqCst);
        let first = [random::u32(), random::u32()];
        assert_eq!(random::seed_quality(), SeedQuality::Source(8));
        assert_eq!(SEEDED_WITH.load(SeqCst), 1);
        // Asked once and then left alone.
        random::u32();
        assert_eq!(SEEDED_WITH.load(SeqCst), 1);
        let mut expected = hermes_kcore::random::Xoshiro128PlusPlus::from_seed_bytes(&[0x5a; 8]);
        assert_eq!(first, [expected.next_u32(), expected.next_u32()]);
    });

    test::case("a_chosen_seed_repeats_itself", || {
        random::seed(42);
        assert_eq!(random::seed_quality(), SeedQuality::Chosen);
        let mut bytes = [0; 21];
        random::fill(&mut bytes);
        let then = random::u32();
        random::seed(42);
        let mut again = [0; 21];
        random::fill(&mut again);
        assert_eq!(bytes, again);
        assert_eq!(random::u32(), then);
        random::seed(43);
        assert_ne!(random::u32(), then);
    });

    test::case("fill_fills_every_length", || {
        random::seed(7);
        let mut seen_or = [0; 300];
        for _ in 0..32 {
            let mut bytes = [0; 300];
            random::fill(&mut bytes);
            for (seen, byte) in seen_or.iter_mut().zip(bytes) {
                *seen |= byte;
            }
        }
        // Over the chunk boundaries too: each byte has been set to something at some point.
        assert!(seen_or.iter().all(|byte| *byte == 0xff));
        random::fill(&mut []);
    });

    test::case("numbers_look_random", || {
        random::seed(99);
        let mut ones = [0u32; 32];
        for _ in 0..4000 {
            let value = random::u32();
            for (bit, count) in ones.iter_mut().enumerate() {
                *count += value >> bit & 1;
            }
        }
        for count in ones {
            assert!((1800..2200).contains(&count), "{}", count);
        }
    });

    test::case("an_interrupt_handler_gets_numbers_too", || {
        static DONE: Semaphore = Semaphore::new(0, 1);
        static VALUE: AtomicU32 = AtomicU32::new(0);
        fn handler() {
            let mut bytes = [0; 4];
            random::fill(&mut bytes);
            VALUE.store(random::u32() ^ u32::from_le_bytes(bytes), SeqCst);
            DONE.give();
        }
        irq::connect(irq::SOFT_LINE, 1, handler).unwrap();
        random::seed(1);
        irq::raise_soft();
        DONE.take(Timeout::Ticks(millis_to_ticks(10_000))).unwrap();
        irq::disconnect(irq::SOFT_LINE);
        let mut expected = hermes_kcore::random::Xoshiro128PlusPlus::from_seed(1);
        let (a, b) = (expected.next_u32(), expected.next_u32());
        assert_eq!(VALUE.load(SeqCst), a ^ b);
    });

    test::finish(7);
    use hermes::Arch;
    hermes::Cpu::exit(hermes::ExitCode::Success)
}

hermes::main!(entry);
