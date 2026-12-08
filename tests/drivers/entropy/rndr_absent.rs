//! RNDRRS asked for on a Cortex-A53, which hasn't FEAT_RNG: the device isn't ready, as ID_AA64ISAR0_EL1 says
//! so, and nothing that asks it runs the instruction, which would be undefined. The board's random numbers fall
//! back to the clock, and the CSPRNG refuses.
#![no_std]
#![no_main]

use hermes::random::{self, SeedQuality};
use hermes_drivers::entropy::{self, EntropyError};

hermes::ktest! {
    fn the_device_isnt_ready() {
        assert!(!hermes::device::get("entropy0").unwrap().is_ready());
    }

    fn asking_it_anyway_fails_rather_than_faults() {
        let device = hermes::device::get("entropy0").unwrap();
        let mut bytes = [0; 8];
        assert_eq!(entropy::of(device).unwrap().fill(&mut bytes), Err(EntropyError::Failed));
    }

    fn random_numbers_take_the_clock() {
        random::u32();
        assert_eq!(random::seed_quality(), SeedQuality::Clock);
    }

    fn the_csprng_refuses() {
        assert!(hermes::crypto::rng::fill(&mut [0; 16]).is_err());
    }
}

hermes::ktest_main!("rndr_absent");
