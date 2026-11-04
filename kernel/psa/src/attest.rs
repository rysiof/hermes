//! Initial Attestation: a token that says what this device is and what it's running, signed with a
//! key only Secure state holds, for a challenge the verifier chose, so it can't be replayed.
//!
//! The token is an EAT as COSE_Sign1 (RFC 9052 §4.2), tagged 18, with ES256: ECDSA on P-256 with
//! SHA-256, `r` then `s`, over the `Signature1` structure. Its claims are those of the PSA
//! attestation token's profile `PSA_2_0_0`, with TF-M's keys for it: the challenge as the nonce
//! (10), the instance ID (256), the profile (265), the client ID (2394), the security lifecycle
//! (2395), the implementation ID (2396), the boot seed (2397), and the software components (2399),
//! each with its measurement type (1), value (2), signer ID (5) and description (6). Keys are in
//! the order deterministic CBOR sorts them in.

use crate::abi::{CHALLENGE_SIZES, Status};
use crate::cbor::{Full, Writer};
use hermes_crypto::hash::sha256;
use hermes_crypto::p256::SigningKey;

pub const PROFILE: &str = "http://arm.com/psa/2.0.0";

pub mod claim {
    pub const NONCE: i64 = 10;
    pub const INSTANCE_ID: i64 = 256;
    pub const PROFILE: i64 = 265;
    pub const CLIENT_ID: i64 = 2394;
    pub const SECURITY_LIFECYCLE: i64 = 2395;
    pub const IMPLEMENTATION_ID: i64 = 2396;
    pub const BOOT_SEED: i64 = 2397;
    pub const SW_COMPONENTS: i64 = 2399;
}

pub mod component {
    pub const MEASUREMENT_TYPE: i64 = 1;
    pub const MEASUREMENT_VALUE: i64 = 2;
    pub const SIGNER_ID: i64 = 5;
    pub const MEASUREMENT_DESCRIPTION: i64 = 6;
}

/// `PSA_LIFECYCLE_UNKNOWN`: nothing here keeps a lifecycle, and debug is wide open on QEMU.
pub const LIFECYCLE_UNKNOWN: i64 = 0x0000;

/// COSE's algorithm number for ES256.
const ES256: i64 = -7;
/// COSE_Sign1's tag.
const COSE_SIGN1: u64 = 18;
/// The UEID type of a random instance ID, which a hash of the key is.
const UEID_RAND: u8 = 0x01;

/// One thing measured at boot.
#[derive(Clone, Copy, Debug)]
pub struct Component {
    /// PSA's names: "SPE" for the Secure image, "NSPE" for the Non-secure one.
    pub kind: &'static str,
    pub measurement: [u8; 32],
}

/// What a token says, apart from the challenge and who asked.
pub struct Identity {
    key: SigningKey,
    instance_id: [u8; 33],
    pub implementation_id: [u8; 32],
    pub boot_seed: [u8; 32],
    pub components: [Component; 2],
}

impl Identity {
    /// From the initial attestation key's secret, which has to be a P-256 scalar.
    pub fn new(
        iak: &[u8; 32],
        implementation_id: [u8; 32],
        boot_seed: [u8; 32],
        components: [Component; 2],
    ) -> Option<Self> {
        let key = SigningKey::from_secret(iak).ok()?;
        let mut instance_id = [UEID_RAND; 33];
        instance_id[1..].copy_from_slice(&sha256(&key.public_key()));
        Some(Self {
            key,
            instance_id,
            implementation_id,
            boot_seed,
            components,
        })
    }

    pub fn public_key(&self) -> [u8; 65] {
        self.key.public_key()
    }

    fn claims(&self, w: &mut Writer, client_id: i32, challenge: &[u8]) -> Result<(), Full> {
        w.map(8)?;
        w.int(claim::NONCE)?;
        w.bytes(challenge)?;
        w.int(claim::INSTANCE_ID)?;
        w.bytes(&self.instance_id)?;
        w.int(claim::PROFILE)?;
        w.text(PROFILE)?;
        w.int(claim::CLIENT_ID)?;
        w.int(client_id.into())?;
        w.int(claim::SECURITY_LIFECYCLE)?;
        w.int(LIFECYCLE_UNKNOWN)?;
        w.int(claim::IMPLEMENTATION_ID)?;
        w.bytes(&self.implementation_id)?;
        w.int(claim::BOOT_SEED)?;
        w.bytes(&self.boot_seed)?;
        w.int(claim::SW_COMPONENTS)?;
        w.array(self.components.len())?;
        for c in &self.components {
            w.map(4)?;
            w.int(component::MEASUREMENT_TYPE)?;
            w.text(c.kind)?;
            w.int(component::MEASUREMENT_VALUE)?;
            w.bytes(&c.measurement)?;
            // Nothing here is signed at boot, so there's no signer to name: all zeros says so.
            w.int(component::SIGNER_ID)?;
            w.bytes(&[0; 32])?;
            w.int(component::MEASUREMENT_DESCRIPTION)?;
            w.text("sha-256")?;
        }
        Ok(())
    }

    /// The token for `challenge`, asked for by `client_id`, into `out`: answers its length.
    pub fn token(&self, client_id: i32, challenge: &[u8], out: &mut [u8]) -> Result<usize, Status> {
        if !CHALLENGE_SIZES.contains(&challenge.len()) {
            return Err(Status::INVALID_ARGUMENT);
        }
        let mut payload = [0; 512];
        let mut w = Writer::new(&mut payload);
        self.claims(&mut w, client_id, challenge)
            .map_err(|_| Status::GENERIC_ERROR)?;
        let payload = w.written();

        // The protected header: { alg: ES256 }.
        let mut protected = [0; 8];
        let mut w = Writer::new(&mut protected);
        w.map(1)
            .and_then(|_| w.int(1))
            .and_then(|_| w.int(ES256))
            .map_err(|_| Status::GENERIC_ERROR)?;
        let protected = w.written();

        // Sig_structure: [ "Signature1", protected, external_aad, payload ].
        let mut to_sign = [0; 640];
        let mut w = Writer::new(&mut to_sign);
        w.array(4)
            .and_then(|_| w.text("Signature1"))
            .and_then(|_| w.bytes(protected))
            .and_then(|_| w.bytes(&[]))
            .and_then(|_| w.bytes(payload))
            .map_err(|_| Status::GENERIC_ERROR)?;
        let signature = self.key.sign_sha256(w.written());

        let mut w = Writer::new(out);
        w.tag(COSE_SIGN1)
            .and_then(|_| w.array(4))
            .and_then(|_| w.bytes(protected))
            .and_then(|_| w.map(0))
            .and_then(|_| w.bytes(payload))
            .and_then(|_| w.bytes(&signature))
            .map_err(|_| Status::BUFFER_TOO_SMALL)?;
        Ok(w.len())
    }

    /// How long the token for a challenge of `size` bytes is: the same for every challenge of it,
    /// as every field has a fixed length.
    pub fn token_size(&self, size: usize) -> Result<usize, Status> {
        let mut out = [0; 768];
        self.token(crate::abi::NONSECURE_CLIENT_ID, &[0; 64][..size.min(64)], &mut out)
            .and_then(|n| {
                if CHALLENGE_SIZES.contains(&size) {
                    Ok(n)
                } else {
                    Err(Status::INVALID_ARGUMENT)
                }
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn identity() -> Identity {
        let components = [
            Component {
                kind: "SPE",
                measurement: [1; 32],
            },
            Component {
                kind: "NSPE",
                measurement: [2; 32],
            },
        ];
        Identity::new(&[0x11; 32], [3; 32], [4; 32], components).unwrap()
    }

    #[test]
    fn a_token_is_cose_sign1_and_its_signature_checks() {
        let identity = identity();
        let mut out = [0; 768];
        let challenge = [0xaa; 32];
        let n = identity.token(-1, &challenge, &mut out).unwrap();
        assert_eq!(identity.token_size(32), Ok(n));
        let token = &out[..n];
        // Tag 18, an array of four, the protected header { 1: -7 } as a byte string.
        assert_eq!(&token[..6], &[0xd2, 0x84, 0x43, 0xa1, 0x01, 0x26]);
        // The payload's map, of eight, begins with the nonce.
        assert_eq!(token[6], 0xa0);
        let len = n - 76;
        assert!((0x100..0x200).contains(&len));
        assert_eq!(&token[7..10], &[0x59, 0x01, len as u8]);
        let payload = &token[10..n - 66];
        assert_eq!(&payload[..4], &[0xa8, 0x0a, 0x58, 0x20]);
        assert_eq!(&payload[4..36], &challenge);
        let signature = &token[n - 64..];
        let mut to_sign = [0; 640];
        let mut w = Writer::new(&mut to_sign);
        w.array(4).unwrap();
        w.text("Signature1").unwrap();
        w.bytes(&[0xa1, 0x01, 0x26]).unwrap();
        w.bytes(&[]).unwrap();
        w.bytes(payload).unwrap();
        let public = identity.public_key();
        assert_eq!(
            hermes_crypto::p256::verify_sha256(&public, w.written(), signature, hermes_crypto::p256::Encoding::Fixed),
            Ok(())
        );
    }

    #[test]
    fn only_psa_challenge_sizes_are_taken() {
        let identity = identity();
        let mut out = [0; 768];
        for size in [0, 16, 31, 33, 64, 65] {
            let result = identity.token(-1, &[0; 80][..size], &mut out);
            assert_eq!(result.is_ok(), size == 64, "{size}");
        }
        assert_eq!(
            identity.token(-1, &[0; 32], &mut out[..100]),
            Err(Status::BUFFER_TOO_SMALL)
        );
        assert_eq!(identity.token_size(20), Err(Status::INVALID_ARGUMENT));
    }
}
