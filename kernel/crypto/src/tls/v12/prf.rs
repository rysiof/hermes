//! TLS 1.2's PRF (RFC 5246 §5): P_hash over HMAC with the suite's hash, SHA-256 or SHA-384, and what
//! TLS makes with it: the master secret, extended (RFC 7627) or not, the key block, and Finished's
//! verify_data.

use crate::hmac::{HmacSha256, HmacSha384};
use zeroize::Zeroize;

/// The hash a suite's PRF and transcript use.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PrfHash {
    Sha256,
    Sha384,
}

impl PrfHash {
    /// How long its hash is.
    pub const fn output_len(self) -> usize {
        match self {
            PrfHash::Sha256 => 32,
            PrfHash::Sha384 => 48,
        }
    }
}

macro_rules! p_hash {
    ($name:ident, $hmac:ty, $len:expr) => {
        /// P_hash(secret, label + seeds...), as much of it as `out` holds.
        fn $name(secret: &[u8], label: &[u8], seeds: &[&[u8]], out: &mut [u8]) {
            let base = <$hmac>::new(secret);
            let mac_seed = |mac: &mut $hmac| {
                mac.update(label);
                seeds.iter().for_each(|seed| mac.update(seed));
            };
            // A(1) = HMAC(secret, seed)
            let mut a = {
                let mut mac = base.clone();
                mac_seed(&mut mac);
                mac.finish()
            };
            for chunk in out.chunks_mut($len) {
                let mut mac = base.clone();
                mac.update(&a);
                mac_seed(&mut mac);
                let mut block = mac.finish();
                chunk.copy_from_slice(&block[..chunk.len()]);
                block.zeroize();
                let mut next = base.clone();
                next.update(&a);
                a = next.finish();
            }
            a.zeroize();
        }
    };
}

p_hash!(p_sha256, HmacSha256, 32);
p_hash!(p_sha384, HmacSha384, 48);

/// PRF(secret, label, seed) = P_hash(secret, label + seed), with the seed in pieces.
pub fn prf(hash: PrfHash, secret: &[u8], label: &[u8], seeds: &[&[u8]], out: &mut [u8]) {
    match hash {
        PrfHash::Sha256 => p_sha256(secret, label, seeds, out),
        PrfHash::Sha384 => p_sha384(secret, label, seeds, out),
    }
}

pub type Master = [u8; 48];

/// RFC 7627's master secret, from the hash of the handshake up to the ClientKeyExchange.
pub fn extended_master_secret(hash: PrfHash, premaster: &[u8], session_hash: &[u8]) -> Master {
    let mut master = [0; 48];
    prf(hash, premaster, b"extended master secret", &[session_hash], &mut master);
    master
}

/// RFC 5246's own master secret, from the two randoms alone. Only for the vectors: a connection here
/// always uses the extended one.
#[cfg(test)]
pub fn master_secret(hash: PrfHash, premaster: &[u8], client_random: &[u8; 32], server_random: &[u8; 32]) -> Master {
    let mut master = [0; 48];
    prf(
        hash,
        premaster,
        b"master secret",
        &[client_random, server_random],
        &mut master,
    );
    master
}

/// The key block: the server's random first, then the client's.
pub fn key_block(hash: PrfHash, master: &Master, client_random: &[u8; 32], server_random: &[u8; 32], out: &mut [u8]) {
    prf(hash, master, b"key expansion", &[server_random, client_random], out);
}

/// What a Finished says, from the hash of the handshake before it.
pub fn verify_data(hash: PrfHash, master: &Master, client: bool, transcript: &[u8]) -> [u8; 12] {
    let label: &[u8] = if client { b"client finished" } else { b"server finished" };
    let mut out = [0; 12];
    prf(hash, master, label, &[transcript], &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::hex_vec as hex;

    /// The vectors posted to the IETF's TLS list for the PRF with SHA-256 and SHA-384, which OpenSSL
    /// 3.5's `kdf TLS1-PRF` gives as well.
    #[test]
    fn as_the_tls_lists_vectors_and_openssl_have_it() {
        let mut out = [0; 100];
        prf(
            PrfHash::Sha256,
            &hex("9bbe436ba940f017b17652849a71db35"),
            b"test label",
            &[&hex("a0ba9f936cda311827a6f796ffd5198c")],
            &mut out,
        );
        assert_eq!(
            out[..],
            hex(concat!(
                "e3f229ba727be17b8d122620557cd453c2aab21d07c3d495329b52d4e61edb5a6b301791e90d35c9c9a46b4e14baf9af0fa0",
                "22f7077def17abfd3797c0564bab4fbc91666e9def9b97fce34f796789baa48082d122ee42c5a72e5a5110fff70187347b66"
            ))[..]
        );
        let mut out = [0; 148];
        prf(
            PrfHash::Sha384,
            &hex("b80b733d6ceefcdc71566ea48e5567df"),
            b"test label",
            &[&hex("cd665cf6a8447dd6ff8b27555edb7465")],
            &mut out,
        );
        assert_eq!(
            out[..],
            hex(concat!(
                "7b0c18e9ced410ed1804f2cfa34a336a1c14dffb4900bb5fd7942107e81c83cde9ca0faa60be9fe34f82b1233c9146a0e534",
                "cb400fed2700884f9dc236f80edd8bfa961144c9e8d792eca722a7b32fc3d416d473ebc2c5fd4abfdad05d9184259b5bf8cd",
                "4d90fa0d31e2dec479e4f1a26066f2eea9a69236a3e52655c9e9aee691c8f3a26854308d5eaa3be85e0990703d73e56f"
            ))[..]
        );
    }

    /// The seed can come in pieces, and asking for less gives the start of more.
    #[test]
    fn pieces_and_prefixes_agree() {
        let mut whole = [0; 80];
        prf(PrfHash::Sha256, b"secret", b"label", &[b"seedseed"], &mut whole);
        let mut pieces = [0; 80];
        prf(
            PrfHash::Sha256,
            b"secret",
            b"label",
            &[b"seed", b"", b"seed"],
            &mut pieces,
        );
        assert_eq!(whole, pieces);
        let mut short = [0; 33];
        prf(PrfHash::Sha256, b"secret", b"label", &[b"seedseed"], &mut short);
        assert_eq!(short[..], whole[..33]);
        let mut other = [0; 80];
        prf(PrfHash::Sha256, b"secret", b"lebal", &[b"seedseed"], &mut other);
        assert_ne!(whole, other);
    }
}
