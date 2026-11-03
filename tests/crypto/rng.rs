//! The CSPRNG, seeded by QEMU's virtio-rng, which reads the host's /dev/urandom: that it seeds itself the
//! first time, reseeds when its interval is up and when it's told, and gives what looks like random bytes.
//! On the simulator, with CONFIG_TEST_RANDOM_GENERATOR, the same from its predictable entropy.
#![no_std]
#![no_main]

use hermes::crypto::rng;
use hermes::sync::Locked;
use hermes::time::Timeout;

hermes::ktest! {
    fn it_seeds_itself_when_first_asked() {
        assert!(!rng::status().seeded);
        let mut first = [0; 32];
        rng::fill(&mut first).unwrap();
        let status = rng::status();
        assert!(status.seeded);
        assert_eq!((status.seedings, status.requests), (1, 1));
        let mut second = [0; 32];
        rng::fill(&mut second).unwrap();
        assert_ne!(first, second);
        assert_ne!(first, [0; 32]);
    }

    fn it_reseeds_when_its_interval_is_up() {
        let before = rng::status();
        let interval = hermes_config::CSPRNG_RESEED_INTERVAL;
        for _ in 0..interval - before.requests {
            rng::u32().unwrap();
        }
        assert_eq!(rng::status().requests, interval);
        assert_eq!(rng::status().seedings, before.seedings);
        rng::u32().unwrap();
        let after = rng::status();
        assert_eq!((after.seedings, after.requests), (before.seedings + 1, 1));
    }

    fn it_reseeds_when_told() {
        let before = rng::status().seedings;
        rng::reseed().unwrap();
        assert_eq!(rng::status().seedings, before + 1);
        assert_eq!(rng::status().requests, 0);
    }

    // Not a test of randomness, which no test can be, but of nothing being badly wrong: a long request,
    // past the DRBG's own limit for one, with as many ones as zeros give or take five deviations, and no
    // byte value missing.
    fn its_bytes_look_random() {
        static BUFFER: Locked<[u8; 70_000]> = Locked::new([0; 70_000]);
        let mut buffer = BUFFER.lock(Timeout::Forever).unwrap();
        rng::fill(&mut *buffer).unwrap();
        let ones: u32 = buffer.iter().map(|byte| byte.count_ones()).sum();
        let bits = buffer.len() as u32 * 8;
        let deviation = 375; // the square root of bits / 4, rounded up
        assert!(ones.abs_diff(bits / 2) < 5 * deviation, "{ones} ones in {bits} bits");
        let mut seen = [false; 256];
        buffer.iter().for_each(|byte| seen[*byte as usize] = true);
        assert!(seen.iter().all(|seen| *seen));
        // The tail, past the first 65536 bytes, isn't a repeat of the head.
        assert_ne!(buffer[65536..65536 + 64], buffer[..64]);
    }
}

hermes::ktest_main!("crypto_rng");
