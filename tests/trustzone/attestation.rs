//! Initial Attestation from Non-secure state: the token's size for each challenge size PSA allows,
//! and nothing for others, then a token for a challenge the host chose, printed for the host to
//! verify with nothing of this image's code. `attestation_check.py` runs this and does that. See
//! docs/DESIGN.md §7.40.
#![no_std]
#![no_main]

use hermes::console::input;
use hermes::println;
use hermes::psa::Status;
use hermes::psa::initial_attestation::{get_token, get_token_size};
use hermes::time::Timeout;

const TOKEN: usize = 768;

fn hex(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        _ => None,
    }
}

hermes::ktest! {
    fn each_challenge_size_has_its_token_size() {
        for size in [32, 48, 64] {
            let mut token = [0; TOKEN];
            let n = get_token(&[0x5a; 64][..size], &mut token).unwrap();
            assert_eq!(get_token_size(size), Ok(n));
            // Tag 18, then an array of four, the first a protected header of ES256.
            assert_eq!(&token[..6], &[0xd2, 0x84, 0x43, 0xa1, 0x01, 0x26]);
        }
    }

    fn other_challenges_and_short_buffers_are_refused() {
        let mut token = [0; TOKEN];
        for size in [0, 16, 31, 33, 65] {
            assert_eq!(get_token(&[0; 65][..size], &mut token), Err(Status::INVALID_ARGUMENT), "{size}");
            assert_eq!(get_token_size(size), Err(Status::INVALID_ARGUMENT), "{size}");
        }
        let n = get_token_size(32).unwrap();
        assert_eq!(get_token(&[0; 32], &mut token[..n - 1]), Err(Status::BUFFER_TOO_SMALL));
    }

    fn a_token_is_the_same_twice_in_a_boot() {
        // RFC 6979's signatures are deterministic, and nothing else changes within a boot.
        let (mut a, mut b) = ([0; TOKEN], [0; TOKEN]);
        let n = get_token(&[1; 48], &mut a).unwrap();
        assert_eq!(get_token(&[1; 48], &mut b), Ok(n));
        assert_eq!(a[..n], b[..n]);
        assert_ne!(get_token(&[2; 48], &mut b).map(|_| a[..n] == b[..n]), Ok(true));
    }

    fn a_token_for_the_hosts_challenge() {
        println!("HERMES-ATTEST challenge?");
        let mut challenge = [0; 64];
        for byte in challenge.iter_mut() {
            let digit = || hex(input::read(Timeout::from_millis(10_000)).expect("the host answers")).expect("hex");
            *byte = digit() << 4 | digit();
        }
        let mut token = [0; TOKEN];
        let n = get_token(&challenge, &mut token).unwrap();
        hermes::print!("HERMES-ATTEST token=");
        for byte in &token[..n] {
            hermes::print!("{byte:02x}");
        }
        println!();
    }
}

hermes::ktest_main!("psa_attestation");
