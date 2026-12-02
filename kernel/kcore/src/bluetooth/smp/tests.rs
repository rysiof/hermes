//! SMP's functions against the specification's sample data, and pairing between two ends, as it should go and
//! each way it can be made to fail. kernel/crypto's AES-CMAC and P-256 are the cryptography.

use super::*;
use std::vec::Vec;

pub(crate) const CRYPTO: Crypto = Crypto {
    cmac: hermes_crypto::cmac::aes_cmac,
    public_key: hermes_crypto::p256::ecdh_public_key,
    dh: hermes_crypto::p256::ecdh,
};

fn hex<const N: usize>(s: &str) -> [u8; N] {
    let s: std::string::String = s.split_whitespace().collect();
    core::array::from_fn(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap())
}

/// Vol 3 Part H Appendix D.
#[test]
fn f4_f5_and_f6_match_the_specifications_sample_data() {
    let u: [u8; 32] = hex("20b003d2 f297be2c 5e2c83a7 e9f9a5b9 eff49111 acf4fddb cc030148 0e359de6");
    let v: [u8; 32] = hex("55188b3d 32f6bb9a 900afcfb eed4e72a 59cb9ac2 f19d7cfb 6b4fdd49 f47fc5fd");
    let x: [u8; 16] = hex("d5cb8454 d177733e ffffb2ec 712baeab");
    assert_eq!(
        f4(&CRYPTO, &u, &v, &x, 0),
        hex::<16>("f2c916f1 07a9bd1c f1eda1be a974872d")
    );

    let w: [u8; 32] = hex("ec0234a3 57c8ad05 341010a6 0a397d9b 99796b13 b4f866f1 868d34f3 73bfa698");
    let n1: [u8; 16] = hex("d5cb8454 d177733e ffffb2ec 712baeab");
    let n2: [u8; 16] = hex("a6e8e7cc 25a75f6e 216583f7 ff3dc4cf");
    let a1: [u8; 7] = hex("00 561237 37bfce");
    let a2: [u8; 7] = hex("00 a71370 2dcfc1");
    let (mac_key, ltk) = f5(&CRYPTO, &w, &n1, &n2, &a1, &a2);
    assert_eq!(mac_key, hex::<16>("2965f176 a1084a02 fd3f6a20 ce636e20"));
    assert_eq!(ltk, hex::<16>("69867911 69d7cd23 980522b5 94750a38"));

    let r: [u8; 16] = hex("12a3343b b453bb54 08da42d2 0c2d0fc8");
    let io: [u8; 3] = hex("010102");
    assert_eq!(
        f6(&CRYPTO, &mac_key, &n1, &n2, &r, &io, &a1, &a2),
        hex::<16>("e3c47398 9cd0e8c5 d26c0b09 da958f61")
    );
}

/// Deterministic, for tests: the pairing's own nonces and keys differ by the seed in the first byte.
fn random_a(out: &mut [u8]) {
    for (i, b) in out.iter_mut().enumerate() {
        *b = (i as u8).wrapping_mul(29).wrapping_add(0x11);
    }
}

fn random_b(out: &mut [u8]) {
    for (i, b) in out.iter_mut().enumerate() {
        *b = (i as u8).wrapping_mul(13).wrapping_add(0x5d);
    }
}

const CENTRAL: Address = Address::new([1, 2, 3, 4, 5, 0xc2], true);
const PERIPHERAL: Address = Address::new([6, 5, 4, 3, 2, 0xc1], true);

/// How a pairing ended at one end, if it did.
type Ended = Option<Result<(), u8>>;

/// Runs the two ends against each other, `tamper` given each PDU on its way, returning each end's result.
fn pair(mut tamper: impl FnMut(bool, &mut Vec<u8>)) -> (Ended, Ended, Pairing, Pairing) {
    let mut a = Pairing::new(true, CRYPTO, random_a);
    let mut b = Pairing::new(false, CRYPTO, random_b);
    let mut to_b: Vec<Vec<u8>> = std::vec![a.start().as_slice().to_vec()];
    let mut to_a: Vec<Vec<u8>> = Vec::new();
    let (mut ra, mut rb) = (None, None);
    for _ in 0..20 {
        for mut p in core::mem::take(&mut to_b) {
            tamper(true, &mut p);
            let o = b.receive(&p, PERIPHERAL, CENTRAL);
            to_a.extend(o.send.iter().flatten().map(|p| p.as_slice().to_vec()));
            rb = rb.or(o.result);
        }
        for mut p in core::mem::take(&mut to_a) {
            tamper(false, &mut p);
            let o = a.receive(&p, CENTRAL, PERIPHERAL);
            to_b.extend(o.send.iter().flatten().map(|p| p.as_slice().to_vec()));
            ra = ra.or(o.result);
        }
    }
    (ra, rb, a, b)
}

#[test]
fn just_works_agrees_on_a_key() {
    let (ra, rb, a, b) = pair(|_, _| {});
    assert_eq!((ra, rb), (Some(Ok(())), Some(Ok(()))));
    assert_eq!(a.ltk, b.ltk);
    assert_ne!(a.ltk, [0; 16]);
}

#[test]
fn a_commitment_that_doesnt_match_its_nonce_fails() {
    let (ra, rb, _, _) = pair(|to_responder, p| {
        if !to_responder && p[0] == code::PAIRING_CONFIRM {
            p[5] ^= 1;
        }
    });
    assert_eq!(ra, Some(Err(reason::CONFIRM_VALUE_FAILED)));
    assert_eq!(rb, Some(Err(reason::CONFIRM_VALUE_FAILED)), "told by Pairing Failed");
}

#[test]
fn a_dhkey_check_that_doesnt_match_fails_at_either_end() {
    for responder_checks in [true, false] {
        let (ra, rb, _, _) = pair(|to_responder, p| {
            if to_responder == responder_checks && p[0] == code::PAIRING_DHKEY_CHECK {
                p[16] ^= 0x80;
            }
        });
        let (checker, other) = if responder_checks { (rb, ra) } else { (ra, rb) };
        assert_eq!(checker, Some(Err(reason::DHKEY_CHECK_FAILED)));
        if responder_checks {
            assert_eq!(other, Some(Err(reason::DHKEY_CHECK_FAILED)));
        }
    }
}

#[test]
fn a_public_key_off_the_curve_or_reflected_is_refused() {
    let (_, rb, _, _) = pair(|to_responder, p| {
        if to_responder && p[0] == code::PAIRING_PUBLIC_KEY {
            p[40] ^= 1;
        }
    });
    assert_eq!(rb, Some(Err(reason::INVALID_PARAMETERS)));
    // The responder's own key sent back to it.
    let mut b = Pairing::new(false, CRYPTO, random_b);
    let mut request = std::vec![code::PAIRING_REQUEST];
    request.extend_from_slice(&[3, 0, 8, 16, 0, 0]);
    b.receive(&request, PERIPHERAL, CENTRAL);
    let own = b.public_key_pdu();
    assert_eq!(
        b.receive(own.as_slice(), PERIPHERAL, CENTRAL).result,
        Some(Err(reason::INVALID_PARAMETERS))
    );
}

#[test]
fn only_secure_connections_with_a_key_of_seven_bytes_or_more() {
    let mut b = Pairing::new(false, CRYPTO, random_b);
    let legacy = [code::PAIRING_REQUEST, 3, 0, 0x01, 16, 0, 0];
    assert_eq!(
        b.receive(&legacy, PERIPHERAL, CENTRAL).result,
        Some(Err(reason::AUTHENTICATION_REQUIREMENTS))
    );
    let mut b = Pairing::new(false, CRYPTO, random_b);
    let short = [code::PAIRING_REQUEST, 3, 0, 0x08, 6, 0, 0];
    assert_eq!(
        b.receive(&short, PERIPHERAL, CENTRAL).result,
        Some(Err(reason::ENCRYPTION_KEY_SIZE))
    );
}

#[test]
fn what_comes_out_of_order_or_malformed_ends_it() {
    let mut b = Pairing::new(false, CRYPTO, random_b);
    assert_eq!(
        b.receive(&[code::PAIRING_RANDOM; 17], PERIPHERAL, CENTRAL).result,
        Some(Err(reason::UNSPECIFIED))
    );
    let mut b = Pairing::new(false, CRYPTO, random_b);
    assert_eq!(
        b.receive(&[code::PAIRING_REQUEST, 3, 0, 8], PERIPHERAL, CENTRAL).result,
        Some(Err(reason::UNSPECIFIED))
    );
    assert_eq!(
        b.receive(&[0x20], PERIPHERAL, CENTRAL).result,
        Some(Err(reason::COMMAND_NOT_SUPPORTED))
    );
}

#[test]
fn a_security_request_starts_the_initiator() {
    let mut b = Pairing::new(false, CRYPTO, random_b);
    let mut a = Pairing::new(true, CRYPTO, random_a);
    let request = b.start();
    assert_eq!(request.as_slice(), &[code::SECURITY_REQUEST, 0x08]);
    let o = a.receive(request.as_slice(), CENTRAL, PERIPHERAL);
    assert_eq!(o.send[0].map(|p| p.as_slice()[0]), Some(code::PAIRING_REQUEST));
}

// Phase 3: §7.67.

fn local(bondable: bool, irk: u8, identity: Address) -> Local {
    Local {
        bondable,
        irk: [irk; 16],
        identity,
    }
}

/// Phases 1 and 2 between `a` and `b`, then phase 3 once both are told the link's encrypted: what each was given.
fn distribute(mut a: Pairing, mut b: Pairing) -> (Option<PeerKeys>, Option<PeerKeys>, Pairing, Pairing) {
    let mut to_b: Vec<Vec<u8>> = std::vec![a.start().as_slice().to_vec()];
    let mut to_a: Vec<Vec<u8>> = Vec::new();
    let (mut ka, mut kb) = (None, None);
    let mut encrypted = false;
    for _ in 0..20 {
        for p in core::mem::take(&mut to_b) {
            let o = b.receive(&p, PERIPHERAL, CENTRAL);
            assert!(!matches!(o.result, Some(Err(_))), "{:?}", o.result);
            to_a.extend(o.send.iter().flatten().map(|p| p.as_slice().to_vec()));
            kb = kb.or(o.distributed);
        }
        for p in core::mem::take(&mut to_a) {
            let o = a.receive(&p, CENTRAL, PERIPHERAL);
            assert!(!matches!(o.result, Some(Err(_))), "{:?}", o.result);
            to_b.extend(o.send.iter().flatten().map(|p| p.as_slice().to_vec()));
            ka = ka.or(o.distributed);
        }
        if !encrypted && a.is_done() && b.is_done() && to_a.is_empty() && to_b.is_empty() {
            // Both ends hear Encryption Change: the responder first here, as it doesn't matter which.
            encrypted = true;
            let o = b.encrypted();
            to_a.extend(o.send.iter().flatten().map(|p| p.as_slice().to_vec()));
            kb = kb.or(o.distributed);
            let o = a.encrypted();
            to_b.extend(o.send.iter().flatten().map(|p| p.as_slice().to_vec()));
            ka = ka.or(o.distributed);
        }
    }
    (ka, kb, a, b)
}

#[test]
fn bonding_ends_distribute_their_identities_responder_first() {
    let a = Pairing::new(true, CRYPTO, random_a).with_keys(local(true, 0xaa, CENTRAL));
    let b = Pairing::new(false, CRYPTO, random_b).with_keys(local(true, 0xbb, PERIPHERAL));
    let (ka, kb, a, b) = distribute(a, b);
    assert!(a.bonding && b.bonding);
    assert_eq!(
        ka,
        Some(PeerKeys {
            irk: Some([0xbb; 16]),
            identity: Some(PERIPHERAL)
        })
    );
    assert_eq!(
        kb,
        Some(PeerKeys {
            irk: Some([0xaa; 16]),
            identity: Some(CENTRAL)
        })
    );
}

#[test]
fn if_either_end_doesnt_bond_nothing_is_distributed() {
    for (bonds_a, bonds_b) in [(true, false), (false, true)] {
        let a = Pairing::new(true, CRYPTO, random_a).with_keys(local(bonds_a, 0xaa, CENTRAL));
        let b = Pairing::new(false, CRYPTO, random_b).with_keys(local(bonds_b, 0xbb, PERIPHERAL));
        let (ka, kb, a, b) = distribute(a, b);
        assert!(!a.bonding && !b.bonding);
        assert_eq!((ka, kb), (Some(PeerKeys::default()), Some(PeerKeys::default())));
    }
}

#[test]
fn a_key_that_wasnt_agreed_ends_it() {
    // The initiator takes no keys, as it doesn't bond: an IRK sent anyway is refused.
    let a = Pairing::new(true, CRYPTO, random_a).with_keys(local(false, 0xaa, CENTRAL));
    let b = Pairing::new(false, CRYPTO, random_b).with_keys(local(true, 0xbb, PERIPHERAL));
    let (_, _, mut a, _) = distribute(a, b);
    let mut irk = std::vec![code::IDENTITY_INFORMATION];
    irk.extend_from_slice(&[0xcc; 16]);
    assert_eq!(
        a.receive(&irk, CENTRAL, PERIPHERAL).result,
        Some(Err(reason::UNSPECIFIED))
    );
    // An identity address before its IRK, likewise.
    let a = Pairing::new(true, CRYPTO, random_a).with_keys(local(true, 0xaa, CENTRAL));
    let b = Pairing::new(false, CRYPTO, random_b).with_keys(local(true, 0xbb, PERIPHERAL));
    let mut a2 = a;
    let mut b2 = b;
    let mut to_b: Vec<Vec<u8>> = std::vec![a2.start().as_slice().to_vec()];
    for _ in 0..10 {
        let mut to_a = Vec::new();
        for p in core::mem::take(&mut to_b) {
            to_a.extend(
                b2.receive(&p, PERIPHERAL, CENTRAL)
                    .send
                    .iter()
                    .flatten()
                    .map(|p| p.as_slice().to_vec()),
            );
        }
        for p in to_a {
            to_b.extend(
                a2.receive(&p, CENTRAL, PERIPHERAL)
                    .send
                    .iter()
                    .flatten()
                    .map(|p| p.as_slice().to_vec()),
            );
        }
    }
    assert!(a2.is_done());
    a2.encrypted();
    let address = [code::IDENTITY_ADDRESS_INFORMATION, 1, 1, 2, 3, 4, 5, 0xc0];
    assert_eq!(
        a2.receive(&address, CENTRAL, PERIPHERAL).result,
        Some(Err(reason::UNSPECIFIED))
    );
}
