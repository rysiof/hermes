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

use core::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use hermes::test;
use hermes::tpm::{self, TpmError};
use hermes::{irq, time};
use hermes_drivers::entropy::{self, EntropyError};
use hermes_drivers::tpm::tis::TpmTis;

/// What's measured, in order: the host is told the same, in `BUILD.bazel`.
const FIRST: &[u8] = b"the first thing hermes measured";
const SECOND: &[u8] = b"and the second";
const PCR: u32 = 10;

/// What a handler that asked for random bytes was told: nothing yet, busy, or anything else.
static TOLD: AtomicUsize = AtomicUsize::new(0);

fn ask_in_a_handler() {
    let source = entropy::of(hermes::device::get("tpm_rng").unwrap()).unwrap();
    let told = match source.fill(&mut [0; 8]) {
        Err(EntropyError::Busy) => 1,
        _ => 2,
    };
    TOLD.store(told, Ordering::Release);
}

/// Memory that looks like the interface of a TPM that's stopped dead: its registers read as they were left.
static DEAD: [AtomicU32; 1024] = [const { AtomicU32::new(0) }; 1024];

/// Starts the dead one with its ACCESS register as given: what that came to, and how long it took.
fn start_the_dead_one(access: u32) -> (Result<(), TpmError>, u64) {
    let set = |offset: usize, value: u32| DEAD[offset / 4].store(value, Ordering::Relaxed);
    set(0x00, access);
    set(0x14, 3 << 28);
    set(0x18, 0);
    set(0xf00, 0x0001_1014);
    let dead = TpmTis::new(DEAD.as_ptr() as usize);
    let before = time::uptime_millis();
    let result = dead.start();
    (result, time::uptime_millis() - before)
}

const CASES: usize = 10;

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
    test::case("it_says_whether_firmware_had_started_it", || {
        // SeaBIOS, on q35: were it to stop, the driver's taking an already started TPM for no failure would be
        // tested by nothing here, and this says so. Nothing runs first on virt.
        let tpm = tpm::get("tpm0").unwrap();
        assert_eq!(tpm.started_by_firmware(), cfg!(target_arch = "x86_64"));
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
    test::case("an_interrupt_handler_is_told_its_busy_and_not_kept_waiting", || {
        irq::connect(irq::SOFT_LINE, 1, ask_in_a_handler).unwrap();
        irq::raise_soft();
        while TOLD.load(Ordering::Acquire) == 0 {
            time::sleep(1);
        }
        irq::disconnect(irq::SOFT_LINE);
        assert_eq!(TOLD.load(Ordering::Acquire), 1);
        // Nobody else was using it.
        let source = entropy::of(hermes::device::get("tpm_rng").unwrap()).unwrap();
        source.fill(&mut [0; 8]).unwrap();
    });
    test::case("one_that_stops_answering_is_given_its_time_and_then_up_on", || {
        const TIMEOUT_MS: u64 = hermes_config::TPM_TIS_TIMEOUT_MS as u64;
        // Never gives the locality; and gives it, and never has room for the first command.
        for access in [0x80, 0xa0] {
            let (result, took) = start_the_dead_one(access);
            assert_eq!(result, Err(TpmError::Timeout));
            assert!(took >= TIMEOUT_MS, "given up on after {took} ms");
        }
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
        assert_eq!(tpm.pcr_read(24), Err(TpmError::NoSuchPcr));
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
