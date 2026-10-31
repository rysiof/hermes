//! The simulator's stand-in, which is repeatable on purpose and is no use for anything secret.
#![no_std]
#![no_main]

use hermes_drivers::entropy;

hermes::ktest! {
    fn it_is_there_without_asking() {
        let device = hermes::device::get("entropy0").unwrap();
        assert!(device.is_ready());
        assert!(entropy::of(device).is_some());
    }

    fn lengths_are_exactly_as_asked_for() {
        let source = entropy::of(hermes::device::get("entropy0").unwrap()).unwrap();
        for length in [0, 1, 7, 8, 9, 64] {
            let mut buffer = [0xa5u8; 80];
            source.fill(&mut buffer[8..8 + length]).unwrap();
            assert!(buffer[..8].iter().all(|b| *b == 0xa5));
            assert!(buffer[8 + length..].iter().all(|b| *b == 0xa5));
            // Nine bytes that are all still as they were would be one in 2^72.
            if length >= 9 {
                assert!(buffer[8..8 + length].iter().any(|b| *b != 0xa5));
            }
        }
    }

    fn output_isnt_constant_or_repeating() {
        let source = entropy::of(hermes::device::get("entropy0").unwrap()).unwrap();
        let mut bytes = [0u8; 2048];
        source.fill(&mut bytes).unwrap();
        let mut counts = [0u32; 256];
        for byte in bytes {
            counts[usize::from(byte)] += 1;
        }
        assert!(counts.iter().filter(|c| **c > 0).count() > 200);
        let mut more = [0u8; 2048];
        source.fill(&mut more).unwrap();
        assert_ne!(bytes, more);
        for period in 1..1024 {
            assert_ne!(bytes[period..], bytes[..2048 - period], "repeats every {period}");
        }
    }
}

hermes::ktest_main!("sim_entropy");
