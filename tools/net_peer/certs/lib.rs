//! The certificates of make.sh, as DER, for images to trust or serve. All of them are for tests: their keys
//! are in the tree for anyone to read.
#![no_std]

/// The Ed25519 CA that issued `SERVER_ED25519`.
pub static CA_ED25519: &[u8] = include_bytes!("ca-ed25519.der");
/// The P-256 CA above `inter-p256`, which issued the P-256 server's certificate.
pub static CA_P256: &[u8] = include_bytes!("ca-p256.der");
/// peer.test and the rest, by Ed25519, issued by `CA_ED25519`.
pub static SERVER_ED25519: &[u8] = include_bytes!("server-ed25519.der");
/// The seed of `SERVER_ED25519`'s key.
pub static SERVER_ED25519_SEED: &[u8; 32] = include_bytes!("server-ed25519.seed");
/// Both anchors, as an image trusts them.
pub static ANCHORS: &[&[u8]] = &[CA_ED25519, CA_P256];
