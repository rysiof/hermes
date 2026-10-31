// Random bytes from a real device, whichever transport this image is told it's on. What's checked
// isn't that they're good, which a few kilobytes can't show, but that they aren't obviously broken.

use hermes_drivers::entropy::{self, Entropy, EntropyError};
use hermes_drivers::virtio::claims;

fn device() -> &'static dyn Entropy {
    entropy::of(hermes::device::get("entropy0").unwrap()).unwrap()
}

/// Busy can only come from something else having it, which these only do where they say so.
fn fill(buffer: &mut [u8]) {
    device().fill(buffer).unwrap();
}

fn looks_random(bytes: &[u8]) {
    let mut counts = [0u32; 256];
    let mut ones = 0;
    for byte in bytes {
        counts[usize::from(*byte)] += 1;
        ones += byte.count_ones();
    }
    // All well away from where random data ends up, which is around 16 for each value and all
    // values seen, and half the bits set, give or take 90.
    let seen = counts.iter().filter(|c| **c > 0).count();
    assert!(seen > 240, "only {seen} different byte values");
    let most = *counts.iter().max().unwrap();
    assert!(most < 64, "one byte value came up {most} times");
    let bits = 8 * bytes.len() as u32;
    assert!(ones.abs_diff(bits / 2) < 700, "{ones} of {bits} bits set");
}

fn repeats_with_period(bytes: &[u8]) -> Option<usize> {
    (1..bytes.len() / 2).find(|period| bytes[*period..] == bytes[..bytes.len() - period])
}

hermes::ktest! {
    fn it_is_on_the_transport_this_test_asked_for() {
        assert!(hermes::device::get("entropy0").unwrap().is_ready());
        assert_eq!(claims(), EXPECTED_CLAIMS);
    }

    fn lengths_are_exactly_as_asked_for() {
        for length in [1, 2, 3, 7, 16, 255, 256, 257, 512, 1000] {
            let mut buffer = [0xa5u8; 1032];
            fill(&mut buffer[16..16 + length]);
            assert!(buffer[..16].iter().all(|b| *b == 0xa5), "before, for {length}");
            assert!(buffer[16 + length..].iter().all(|b| *b == 0xa5), "after, for {length}");
        }
    }

    fn nothing_asked_for_is_nothing_done() {
        fill(&mut []);
    }

    fn long_output_isnt_constant_or_repeating() {
        let mut bytes = [0u8; 4096];
        fill(&mut bytes);
        looks_random(&bytes);
        assert_eq!(repeats_with_period(&bytes), None);
    }

    fn the_ends_of_requests_arent_stale() {
        // Exactly one request's worth, then just past it, so the tail of each is what was fresh.
        let mut first = [0u8; 257];
        let mut second = [0u8; 257];
        fill(&mut first);
        fill(&mut second);
        assert_ne!(first[200..], second[200..]);
        // Any one random byte can be zero, one time in 256, but not this many in a row.
        let mut last_bytes = first[256] | second[256];
        for _ in 0..30 {
            fill(&mut second);
            last_bytes |= second[256];
        }
        assert_ne!(last_bytes, 0, "the byte past one request's worth never got filled");
        looks_random_tail(&first);
    }

    fn one_request_never_repeats_the_last() {
        let mut last = [0u8; 32];
        fill(&mut last);
        for _ in 0..200 {
            let mut now = [0u8; 32];
            fill(&mut now);
            assert_ne!(now, last);
            last = now;
        }
    }

    fn small_requests_add_up_to_random_output() {
        let mut bytes = [0u8; 2048];
        for chunk in bytes.chunks_mut(5) {
            fill(chunk);
        }
        let mut counts = [0u32; 256];
        for byte in &bytes {
            counts[usize::from(*byte)] += 1;
        }
        assert!(counts.iter().filter(|c| **c > 0).count() > 200);
        assert_eq!(repeats_with_period(&bytes), None);
    }
}

fn looks_random_tail(bytes: &[u8]) {
    let distinct = (0..=255u8).filter(|value| bytes.contains(value)).count();
    assert!(distinct > 100, "only {distinct} different byte values in 257 bytes");
}

hermes::ktest_main!("virtio_rng");

// What it's like when two threads want it at once. It's a test of this driver alone, in that the
// thread only has any effect because a request takes many instructions, so in the end it only
// shows what it says if it was seen to run into the lock.
#[cfg(CONFIG_MULTITHREADING)]
mod threads {
    use super::*;
    use core::sync::atomic::{AtomicBool, AtomicU32, Ordering::SeqCst};
    use hermes::thread::sleep;

    static STOP: AtomicBool = AtomicBool::new(false);
    static BUSY: AtomicU32 = AtomicU32::new(0);
    static FAILED: AtomicU32 = AtomicU32::new(0);
    static WENT: AtomicU32 = AtomicU32::new(0);

    fn rival() {
        while !STOP.load(SeqCst) {
            sleep(1);
            let mut buffer = [0; 16];
            match device().fill(&mut buffer) {
                Ok(()) => {
                    WENT.fetch_add(1, SeqCst);
                }
                Err(EntropyError::Busy) => {
                    BUSY.fetch_add(1, SeqCst);
                }
                Err(EntropyError::Failed) => {
                    FAILED.fetch_add(1, SeqCst);
                }
            }
        }
    }

    hermes::thread!(RIVAL, stack = 4096, priority = 2, rival);

    hermes::ktest! {
        fn a_thread_that_finds_it_in_use_is_told() {
            RIVAL.start();
            let mut bytes = [0u8; 256];
            // Keep going until the rival runs into the lock, however long that takes. The limit
            // is only there for when it never does, as with no lock it wouldn't.
            for _ in 0..200_000 {
                loop {
                    match device().fill(&mut bytes) {
                        Ok(()) => break,
                        Err(EntropyError::Busy) => BUSY.fetch_add(1, SeqCst),
                        Err(EntropyError::Failed) => panic!("main thread found it failed"),
                    };
                }
                if BUSY.load(SeqCst) > 0 {
                    break;
                }
            }
            STOP.store(true, SeqCst);
            RIVAL.join();
            assert_eq!(FAILED.load(SeqCst), 0);
            assert!(BUSY.load(SeqCst) > 0, "two threads went in at once {} times", WENT.load(SeqCst));
        }
    }
}
