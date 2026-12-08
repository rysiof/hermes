//! An entropy device on QEMU's model of it, whichever this image's devicetree has as `entropy0`: Arm's RNDRRS,
//! RISC-V's seed CSR, the nRF51's RNG, the MAX78000's TRNG or the BCM2835's RNG. QEMU gives each the host's
//! random bytes. What's checked isn't that they're good, which a few kilobytes can't show, but that the driver
//! hands them over whole and fresh: a byte histogram held to chi-squared, ones and zeros, no repeats, every
//! length exactly filled. Then the board's random numbers and, where there's room, the CSPRNG are seeded by it.
#![no_std]
#![no_main]

use hermes_drivers::entropy::{self, Entropy};

/// On the stack, which is 2 KiB with SMALL_RAM, as on the nRF51, whose 167 µs a byte it also suits.
#[cfg(CONFIG_SMALL_RAM)]
const LONG: usize = 1024;
#[cfg(not(CONFIG_SMALL_RAM))]
const LONG: usize = 4096;
/// Half the square root of the number of bits: a deviation of the count of ones.
const DEVIATION: u32 = if LONG == 1024 { 46 } else { 91 };

fn device() -> &'static dyn Entropy {
    entropy::of(hermes::device::get("entropy0").unwrap()).unwrap()
}

fn fill(buffer: &mut [u8]) {
    device().fill(buffer).unwrap();
}

fn repeats_with_period(bytes: &[u8]) -> Option<usize> {
    (1..bytes.len() / 2).find(|period| bytes[*period..] == bytes[..bytes.len() - period])
}

hermes::ktest! {
    fn it_is_ready() {
        assert!(hermes::device::get("entropy0").unwrap().is_ready());
    }

    fn lengths_are_exactly_as_asked_for() {
        for length in [1, 2, 3, 5, 7, 8, 9, 16, 31, 64, 65] {
            let mut buffer = [0xa5u8; 96];
            fill(&mut buffer[16..16 + length]);
            assert!(buffer[..16].iter().all(|b| *b == 0xa5), "before, for {length}");
            assert!(buffer[16 + length..].iter().all(|b| *b == 0xa5), "after, for {length}");
        }
    }

    fn nothing_asked_for_is_nothing_done() {
        fill(&mut []);
    }

    // Chi-squared of the byte counts, with 255 degrees of freedom, is below 400 but one time in about 10^8 for
    // random bytes; the ones are within six deviations of half.
    fn long_output_passes_chi_squared_and_monobit() {
        let mut bytes = [0u8; LONG];
        fill(&mut bytes);
        let mut counts = [0u16; 256];
        let mut ones = 0;
        for byte in &bytes {
            counts[usize::from(*byte)] += 1;
            ones += byte.count_ones();
        }
        let expected = (LONG / 256) as u32;
        let squares: u32 = counts.iter().map(|count| u32::from(*count).abs_diff(expected).pow(2)).sum();
        let chi_squared = squares / expected;
        assert!(chi_squared < 400, "chi-squared {chi_squared}");
        let bits = 8 * LONG as u32;
        assert!(ones.abs_diff(bits / 2) < 6 * DEVIATION, "{ones} of {bits} bits set");
        assert_eq!(repeats_with_period(&bytes), None);
    }

    fn one_request_never_repeats_the_last() {
        let mut last = [0u8; 16];
        fill(&mut last);
        for _ in 0..64 {
            let mut now = [0u8; 16];
            fill(&mut now);
            assert_ne!(now, last);
            last = now;
        }
    }

    fn small_requests_add_up_to_random_output() {
        let mut bytes = [0u8; 1024];
        for chunk in bytes.chunks_mut(3) {
            fill(chunk);
        }
        let distinct = (0..=255u8).filter(|value| bytes.contains(value)).count();
        assert!(distinct > 200, "only {distinct} different byte values");
        assert_eq!(repeats_with_period(&bytes), None);
    }

    fn the_boards_random_numbers_are_seeded_by_it() {
        let first = hermes::random::u32();
        assert_eq!(hermes::random::seed_quality(), hermes::random::SeedQuality::Source(16));
        assert_ne!((first, hermes::random::u32()), (hermes::random::u32(), hermes::random::u32()));
    }
}

#[cfg(CONFIG_CSPRNG)]
mod csprng {
    hermes::ktest! {
        fn the_csprng_takes_it_as_a_seed() {
            let mut first = [0; 32];
            hermes::crypto::rng::fill(&mut first).unwrap();
            assert!(hermes::crypto::rng::status().seeded);
            let mut second = [0; 32];
            hermes::crypto::rng::fill(&mut second).unwrap();
            assert_ne!(first, second);
        }
    }
}

hermes::ktest_main!("entropy");
