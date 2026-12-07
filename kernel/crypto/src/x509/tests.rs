//! Against certificates OpenSSL made, by tools/net_peer/certs/make.sh, which OpenSSL also agrees about.

use super::*;

macro_rules! cert {
    ($name:literal) => {
        include_bytes!(concat!("../../../../tools/net_peer/certs/", $name, ".der")).as_slice()
    };
}

const CA_ED25519: &[u8] = cert!("ca-ed25519");
const CA_P256: &[u8] = cert!("ca-p256");
const CA_OTHER: &[u8] = cert!("ca-other");
const INTER_P256: &[u8] = cert!("inter-p256");
const INTER2_P256: &[u8] = cert!("inter2-p256");
const SERVER_ED25519: &[u8] = cert!("server-ed25519");
const SERVER_P256: &[u8] = cert!("server-p256");
const EXPIRED: &[u8] = cert!("expired");
const RSA: &[u8] = cert!("rsa");
const OTHER: &[u8] = cert!("other");
const BY_LEAF: &[u8] = cert!("by-leaf");
const TOO_DEEP: &[u8] = cert!("too-deep");

/// 2026-11-03, when these were made, and within all of the good ones.
const NOW: i64 = 1_793_664_000;

fn trust() -> Trust<'static> {
    Trust {
        anchors: &[CA_ED25519, CA_P256],
        now: Some(NOW),
    }
}

#[test]
fn what_openssl_wrote_reads_back() {
    let ca = Certificate::parse(CA_ED25519).unwrap();
    assert!(ca.is_ca);
    assert_eq!(ca.key_usage.map(|usage| usage & KEY_CERT_SIGN), Some(KEY_CERT_SIGN));
    assert_eq!(ca.subject, ca.issuer);
    let leaf = Certificate::parse(SERVER_ED25519).unwrap();
    assert!(!leaf.is_ca && leaf.server_auth);
    assert_eq!(leaf.issuer, ca.subject);
    assert_eq!(leaf.signature_algorithm, SignatureAlgorithm::Ed25519);
    assert!(matches!(leaf.public_key, Some(PublicKey::Ed25519(_))));
    assert_eq!(
        Certificate::parse(INTER_P256).unwrap().signature_algorithm,
        SignatureAlgorithm::EcdsaSha384
    );
    assert_eq!(Certificate::parse(INTER_P256).unwrap().path_length, Some(0));
    assert_eq!(
        Certificate::parse(SERVER_P256).unwrap().signature_algorithm,
        SignatureAlgorithm::EcdsaSha256
    );
    // 2126 is past what UTCTime can say, so it's GeneralizedTime.
    assert_eq!(leaf.not_after, 4_922_899_200);
}

#[test]
fn an_ed25519_chain_is_trusted_for_its_names() {
    for name in [
        "peer.test",
        "PEER.test",
        "peer.test.",
        "x.peer.test",
        "10.0.2.2",
        "127.0.0.1",
    ] {
        let key = verify_chain(&[SERVER_ED25519], name, &trust()).unwrap_or_else(|e| panic!("{name}: {e:?}"));
        assert!(matches!(key, PublicKey::Ed25519(_)));
    }
}

#[test]
fn not_for_other_names() {
    for name in [
        "other.test",
        "test",
        "x.y.peer.test",
        "peer.test.evil",
        "evilpeer.test",
        "10.0.2.3",
        "::1",
        "",
    ] {
        assert_eq!(
            verify_chain(&[SERVER_ED25519], name, &trust()),
            Err(X509Error::WrongName),
            "{name}"
        );
    }
}

#[test]
fn a_p256_chain_needs_its_intermediate() {
    let key = verify_chain(&[SERVER_P256, INTER_P256], "peer.test", &trust()).unwrap();
    assert!(matches!(key, PublicKey::P256(_)));
    assert_eq!(
        verify_chain(&[SERVER_P256], "peer.test", &trust()),
        Err(X509Error::UnknownIssuer)
    );
    // A server may send its root too, or more than it needs.
    verify_chain(&[SERVER_P256, INTER_P256, CA_P256], "peer.test", &trust()).unwrap();
    verify_chain(&[SERVER_P256, CA_OTHER, INTER_P256], "peer.test", &trust()).unwrap();
}

#[test]
fn only_the_anchors_are_trusted() {
    assert_eq!(
        verify_chain(&[OTHER], "peer.test", &trust()),
        Err(X509Error::UnknownIssuer)
    );
    // A CA sent by the server is just another certificate, not an anchor.
    assert_eq!(
        verify_chain(&[OTHER, CA_OTHER], "peer.test", &trust()),
        Err(X509Error::UnknownIssuer)
    );
    let only_ed25519 = Trust {
        anchors: &[CA_ED25519],
        now: Some(NOW),
    };
    assert_eq!(
        verify_chain(&[SERVER_P256, INTER_P256], "peer.test", &only_ed25519),
        Err(X509Error::UnknownIssuer)
    );
}

#[test]
fn time_is_checked_when_it_is_known() {
    assert_eq!(verify_chain(&[EXPIRED], "peer.test", &trust()), Err(X509Error::Expired));
    let in_2020 = Trust {
        anchors: &[CA_ED25519],
        now: Some(1_593_561_600),
    };
    // Its issuer isn't valid until 2026, so the chain isn't either.
    assert_eq!(
        verify_chain(&[EXPIRED], "peer.test", &in_2020),
        Err(X509Error::NotYetValid)
    );
    let unknown = Trust {
        anchors: &[CA_ED25519],
        now: None,
    };
    verify_chain(&[EXPIRED], "peer.test", &unknown).unwrap();
}

#[test]
fn rsa_is_refused_as_unsupported() {
    assert_eq!(verify_chain(&[RSA], "peer.test", &trust()), Err(X509Error::Unsupported));
}

#[test]
fn issuers_have_to_be_cas_within_their_path_lengths() {
    assert_eq!(
        verify_chain(&[BY_LEAF, SERVER_ED25519], "peer.test", &trust()),
        Err(X509Error::NotACa)
    );
    assert_eq!(
        verify_chain(&[TOO_DEEP, INTER2_P256, INTER_P256], "peer.test", &trust()),
        Err(X509Error::NotACa)
    );
}

#[test]
fn every_byte_of_a_certificate_matters() {
    for certificate in [SERVER_ED25519, SERVER_P256] {
        for at in 0..certificate.len() {
            for flip in [0x01, 0x80] {
                let mut changed = certificate.to_vec();
                changed[at] ^= flip;
                let result = verify_chain(&[&changed, INTER_P256], "peer.test", &trust());
                assert!(
                    result.is_err(),
                    "byte {at} ^ {flip:#x} of {} went unnoticed",
                    certificate.len()
                );
            }
        }
    }
}

/// Garbage made of real certificates: truncated, spliced and scribbled on. Nothing may panic, or loop.
#[test]
fn mangled_certificates_never_panic() {
    extern crate std;
    let mut state = 0x9e37_79b9u32;
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        state
    };
    let sources = [SERVER_ED25519, SERVER_P256, INTER_P256, CA_P256, RSA, EXPIRED];
    for _ in 0..20_000 {
        let source = sources[next() as usize % sources.len()];
        let mut data = source.to_vec();
        for _ in 0..1 + next() % 8 {
            let at = next() as usize % data.len();
            match next() % 4 {
                0 => data[at] = next() as u8,
                1 => data.truncate(at.max(1)),
                2 => data.insert(at, next() as u8),
                _ => {
                    let other = sources[next() as usize % sources.len()];
                    let from = next() as usize % other.len();
                    data.extend_from_slice(&other[from..]);
                }
            }
        }
        let _ = Certificate::parse(&data);
        let _ = verify_chain(&[&data, INTER_P256], "peer.test", &trust());
        let _ = verify_chain(&[SERVER_P256, &data], "peer.test", &trust());
        let _ = private_key(&data);
    }
}

/// The keys make.sh writes as DER, read back to what OpenSSL generated: each is its certificate's.
#[test]
fn private_keys_as_openssl_writes_them() {
    let ed25519 = include_bytes!("../../../../tools/net_peer/certs/server-ed25519.key.der");
    let seed = include_bytes!("../../../../tools/net_peer/certs/server-ed25519.seed");
    assert_eq!(private_key(ed25519), Ok(PrivateKey::Ed25519(*seed)));
    let scalar = *include_bytes!("../../../../tools/net_peer/certs/server-p256.scalar");
    for der in [
        &include_bytes!("../../../../tools/net_peer/certs/server-p256.key.der")[..],
        include_bytes!("../../../../tools/net_peer/certs/server-p256.sec1.der"),
    ] {
        assert_eq!(private_key(der), Ok(PrivateKey::P256(scalar)));
    }
    let leaf = Certificate::parse(SERVER_P256).unwrap();
    let key = crate::p256::SigningKey::from_secret(&scalar).unwrap();
    assert_eq!(leaf.public_key, Some(PublicKey::P256(&key.public_key())));
    let rsa = include_bytes!("../../../../tools/net_peer/certs/rsa.key.der");
    assert_eq!(private_key(rsa), Err(X509Error::Unsupported));
    for bad in [&ed25519[..ed25519.len() - 1], &[0x30, 0x00], &[]] {
        assert!(private_key(bad).is_err());
    }
}
