//! A TPM 2.0 behind QEMU's TIS interface, `tpm-tis` on q35 and `tpm-tis-device` on Arm's virt, which is
//! swtpm on the host: found, started, asked for random bytes, and its PCR 10 extended. The run ends with
//! Shutdown(STATE), and the host then starts swtpm again on the same state and holds PCR 10 against its own
//! SHA-256 of the same texts: see `tools/tpm_peer/swtpm_peer.py`.
//!
//! On q35 SeaBIOS finds the TPM first, starts it and measures itself into PCRs 0 to 7, so there the driver's
//! Startup is answered TPM_RC_INITIALIZE, and that being no failure is what lets any of this pass. On virt
//! nothing runs first, and the Startup is the driver's own.
//!
//! The cases run in the order written, as the last one must be last: `ktest!` promises no order.
#![no_std]
#![no_main]

use hermes::test;
use hermes::tpm::{self, TpmError};
use hermes_drivers::entropy::{self, EntropyError};

/// What's measured, in order: the host is told the same, in `BUILD.bazel`.
const FIRST: &[u8] = b"the first thing hermes measured";
const SECOND: &[u8] = b"and the second";
const PCR: u32 = 10;

const CASES: usize = 7;

fn entry() {
    test::begin("tpm", CASES);
    test::case("the_tpm_is_found_and_says_what_it_is", || {
        let tpm = tpm::get("tpm0").expect("the TPM should have started");
        let identity = tpm.identity().unwrap();
        // QEMU's TIS says it's IBM's, as swtpm's libtpms does of itself.
        assert_eq!(identity.vendor, 0x1014);
        assert_eq!(identity.device, 0x0001);
        assert_eq!(&tpm.manufacturer().unwrap()[..3], b"IBM");
        assert!(tpm::get("uart0").is_none());
    });
    test::case("its_random_bytes_differ_each_time", || {
        let tpm = tpm::get("tpm0").unwrap();
        // More than one GetRandom's worth, and not a multiple of it.
        let mut one = [0; 100];
        let mut two = [0; 100];
        tpm.get_random(&mut one).unwrap();
        tpm.get_random(&mut two).unwrap();
        assert_ne!(one, two);
        // No stretch of it left unfilled: sixteen zeros in a row would be one chance in 2^128.
        for bytes in [&one, &two] {
            assert!(bytes.chunks(16).all(|piece| piece.iter().any(|byte| *byte != 0)));
        }
        tpm.get_random(&mut []).unwrap();
    });
    test::case("it_is_an_entropy_source", || {
        let device = hermes::device::get("tpm_rng").unwrap();
        assert!(device.is_ready());
        let source = entropy::of(device).unwrap();
        let mut one = [0; 48];
        let mut two = [0; 48];
        assert_eq!(source.fill(&mut one), Ok::<(), EntropyError>(()));
        source.fill(&mut two).unwrap();
        assert_ne!(one, two);
        assert!(one.chunks(16).all(|piece| piece.iter().any(|byte| *byte != 0)));
    });
    test::case("a_pcr_starts_at_zeros_and_is_extended_by_what_is_measured", || {
        let tpm = tpm::get("tpm0").unwrap();
        assert_eq!(tpm.pcr_read(PCR), Ok([0; 32]));
        let first = tpm::measure(tpm, PCR, FIRST).unwrap();
        let after_one = tpm.pcr_read(PCR).unwrap();
        assert_eq!(after_one, tpm::replay([0; 32], &[first]));
        assert_ne!(after_one, first);
        let second = tpm::measure(tpm, PCR, SECOND).unwrap();
        let after_two = tpm.pcr_read(PCR).unwrap();
        assert_eq!(after_two, tpm::replay([0; 32], &[first, second]));
        assert_eq!(after_two, tpm::replay(after_one, &[second]));
        // The other order is another value, and its neighbours haven't moved.
        assert_ne!(after_two, tpm::replay([0; 32], &[second, first]));
        assert_eq!(tpm.pcr_read(PCR - 1), Ok([0; 32]));
        assert_eq!(tpm.pcr_read(PCR + 1), Ok([0; 32]));
    });
    test::case("pcrs_that_only_a_higher_locality_resets_start_at_ones", || {
        // The TPM's own rule, which nothing here could make up: PCRs 17 to 22 are all ones until a
        // dynamic launch resets them, and the rest start at zeros.
        let tpm = tpm::get("tpm0").unwrap();
        assert_eq!(tpm.pcr_read(17), Ok([0xff; 32]));
        assert_eq!(tpm.pcr_read(22), Ok([0xff; 32]));
        assert_eq!(tpm.pcr_read(16), Ok([0; 32]));
        assert_eq!(tpm.pcr_read(23), Ok([0; 32]));
    });
    test::case("what_the_tpm_refuses_comes_back_as_its_code", || {
        let tpm = tpm::get("tpm0").unwrap();
        // No PCR 24, which isn't asked of it.
        assert_eq!(tpm.pcr_read(24), Err(TpmError::Malformed));
        // Locality 0 may not extend PCR 17: TPM_RC_LOCALITY.
        assert_eq!(tpm.pcr_extend(17, &[1; 32]), Err(TpmError::Code(0x907)));
        // And it still answers after.
        assert_eq!(tpm.pcr_read(17), Ok([0xff; 32]));
    });
    test::case("its_state_is_saved_for_the_host_to_look_at", || {
        let tpm = tpm::get("tpm0").unwrap();
        tpm.shutdown(true).unwrap();
    });
    test::finish(CASES);
    hermes::exit(hermes::ExitCode::Success)
}

hermes::main!(entry);
