//! Without an entropy device, or with only the simulator's, the CSPRNG gives nothing at all, rather than
//! numbers from the clock that would look just as random.
#![no_std]
#![no_main]

use hermes::crypto::rng::{self, RngError};

hermes::ktest! {
    fn nothing_without_entropy() {
        let mut out = [0xaa; 16];
        assert_eq!(rng::fill(&mut out), Err(RngError::NoEntropy));
        assert_eq!(out, [0xaa; 16]);
        assert_eq!(rng::u32(), Err(RngError::NoEntropy));
        assert_eq!(rng::reseed(), Err(RngError::NoEntropy));
        assert!(!rng::status().seeded);
    }
}

hermes::ktest_main!("crypto_rng_refused");
