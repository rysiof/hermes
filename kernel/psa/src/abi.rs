//! What the Non-secure client and the Secure services agree on: how a call is made, what its
//! buffers hold, and what its answer means. The numbers are PSA's, from the Certified Crypto API
//! 1.1, the Secure Storage API 1.0 and the Attestation API 1.0, wherever PSA has one.
//!
//! A call is the Secure image's `Call::Psa` veneer, with three words: a control word saying which
//! function of which service, and how many buffers each way, then the addresses of the `in` and
//! `out` arrays of [`IoVec`], as FF-M's `psa_call` has them. The answer's low word is the status.
//! The Secure image writes how much of each `out` buffer it filled back into that `IoVec`'s `len`.

/// A PSA status: zero for success, and PSA's negative codes for each way of failing.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Status(pub i32);

impl Status {
    pub const SUCCESS: Self = Self(0);
    /// FF-M's: the call itself was malformed, such as a buffer the caller couldn't use itself.
    pub const PROGRAMMER_ERROR: Self = Self(-129);
    /// FF-M's: the service isn't in this Secure image.
    pub const CONNECTION_REFUSED: Self = Self(-130);
    /// FF-M's: another call is inside the Secure image already.
    pub const CONNECTION_BUSY: Self = Self(-131);
    pub const GENERIC_ERROR: Self = Self(-132);
    pub const NOT_PERMITTED: Self = Self(-133);
    pub const NOT_SUPPORTED: Self = Self(-134);
    pub const INVALID_ARGUMENT: Self = Self(-135);
    pub const INVALID_HANDLE: Self = Self(-136);
    pub const BAD_STATE: Self = Self(-137);
    pub const BUFFER_TOO_SMALL: Self = Self(-138);
    pub const ALREADY_EXISTS: Self = Self(-139);
    pub const DOES_NOT_EXIST: Self = Self(-140);
    pub const INSUFFICIENT_MEMORY: Self = Self(-141);
    pub const INSUFFICIENT_STORAGE: Self = Self(-142);
    pub const INSUFFICIENT_DATA: Self = Self(-143);
    pub const COMMUNICATION_FAILURE: Self = Self(-145);
    pub const STORAGE_FAILURE: Self = Self(-146);
    pub const INSUFFICIENT_ENTROPY: Self = Self(-148);
    pub const INVALID_SIGNATURE: Self = Self(-149);
    pub const CORRUPTION_DETECTED: Self = Self(-151);
    pub const DATA_CORRUPT: Self = Self(-152);

    /// The status in the low word of the veneer's answer.
    pub const fn from_answer(answer: u64) -> Self {
        Self(answer as u32 as i32)
    }

    pub const fn to_answer(self) -> u64 {
        self.0 as u32 as u64
    }
}

/// The services, as FF-M's service IDs would name them.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum Service {
    Crypto = 1,
    InternalTrustedStorage = 2,
    ProtectedStorage = 3,
    InitialAttestation = 4,
}

impl Service {
    pub const fn from_u8(value: u8) -> Option<Self> {
        Some(match value {
            1 => Self::Crypto,
            2 => Self::InternalTrustedStorage,
            3 => Self::ProtectedStorage,
            4 => Self::InitialAttestation,
            _ => return None,
        })
    }
}

/// The functions of the crypto service. Each says what its buffers are.
pub mod crypto_fn {
    /// in: attributes, key data. out: the key's ID.
    pub const IMPORT_KEY: u8 = 1;
    /// in: attributes. out: the key's ID.
    pub const GENERATE_KEY: u8 = 2;
    /// in: the key's ID.
    pub const DESTROY_KEY: u8 = 3;
    /// in: the key's ID. out: its attributes.
    pub const GET_KEY_ATTRIBUTES: u8 = 4;
    /// in: the key's ID. out: the key, if its policy allows.
    pub const EXPORT_KEY: u8 = 5;
    /// in: the key's ID. out: its public half.
    pub const EXPORT_PUBLIC_KEY: u8 = 6;
    /// in: an operation, the message. out: the signature.
    pub const SIGN_MESSAGE: u8 = 7;
    /// in: an operation, the message, the signature.
    pub const VERIFY_MESSAGE: u8 = 8;
    /// in: an operation, the hash. out: the signature.
    pub const SIGN_HASH: u8 = 9;
    /// in: an operation, the hash, the signature.
    pub const VERIFY_HASH: u8 = 10;
    /// in: an operation, the nonce, the additional data, the plaintext. out: ciphertext then tag.
    pub const AEAD_ENCRYPT: u8 = 11;
    /// in: an operation, the nonce, the additional data, ciphertext then tag. out: the plaintext.
    pub const AEAD_DECRYPT: u8 = 12;
    /// in: an operation with no key, the input. out: the hash.
    pub const HASH_COMPUTE: u8 = 13;
    /// out: random bytes, as many as it holds.
    pub const GENERATE_RANDOM: u8 = 14;
}

/// The functions of both storage services.
pub mod storage_fn {
    /// in: a storage header with the flags, the data.
    pub const SET: u8 = 1;
    /// in: a storage header with the offset. out: the data from there.
    pub const GET: u8 = 2;
    /// in: a storage header. out: a `StorageInfo`.
    pub const GET_INFO: u8 = 3;
    /// in: a storage header.
    pub const REMOVE: u8 = 4;
}

/// The functions of the attestation service.
pub mod attest_fn {
    /// in: the challenge. out: the token.
    pub const GET_TOKEN: u8 = 1;
    /// in: the challenge's size, as a word. out: the token's size, as a word.
    pub const GET_TOKEN_SIZE: u8 = 2;
}

/// At most this many buffers each way, as FF-M's `PSA_MAX_IOVEC`.
pub const MAX_IOVEC: usize = 4;
/// The most the Secure image takes in one buffer, or gives back in one.
pub const MAX_BUFFER: usize = 1024;

/// One buffer, as FF-M's `psa_invec` and `psa_outvec` are on a 32-bit machine.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
#[repr(C)]
pub struct IoVec {
    pub base: u32,
    pub len: u32,
}

/// The first word of a call.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Control {
    pub service: u8,
    pub function: u8,
    pub ins: usize,
    pub outs: usize,
}

impl Control {
    pub const fn to_word(self) -> u32 {
        (self.service as u32) << 24
            | (self.ins as u32 & 0xf) << 20
            | (self.outs as u32 & 0xf) << 16
            | self.function as u32
    }

    pub const fn from_word(word: u32) -> Self {
        Self {
            service: (word >> 24) as u8,
            function: word as u8,
            ins: (word >> 20 & 0xf) as usize,
            outs: (word >> 16 & 0xf) as usize,
        }
    }
}

/// PSA's `psa_key_type_t`.
pub mod key_type {
    pub const AES: u16 = 0x2400;
    pub const CHACHA20: u16 = 0x2004;
    /// `PSA_KEY_TYPE_ECC_KEY_PAIR(PSA_ECC_FAMILY_SECP_R1)`
    pub const ECC_KEY_PAIR_SECP_R1: u16 = 0x7112;
    pub const ECC_PUBLIC_KEY_SECP_R1: u16 = 0x4112;
    /// `PSA_KEY_TYPE_ECC_KEY_PAIR(PSA_ECC_FAMILY_TWISTED_EDWARDS)`
    pub const ECC_KEY_PAIR_TWISTED_EDWARDS: u16 = 0x7142;
    pub const ECC_PUBLIC_KEY_TWISTED_EDWARDS: u16 = 0x4142;

    /// Whether there's nothing secret in a key of this type.
    pub const fn is_public(key_type: u16) -> bool {
        key_type & 0x7000 == 0x4000
    }
}

/// PSA's `psa_algorithm_t`.
pub mod alg {
    pub const SHA_256: u32 = 0x0200_0009;
    pub const SHA_384: u32 = 0x0200_000a;
    pub const SHA_512: u32 = 0x0200_000b;
    /// `PSA_ALG_ECDSA(PSA_ALG_SHA_256)`. Signed here with `k` from RFC 6979, which is a way of
    /// choosing it that a verifier can't tell from a random one.
    pub const ECDSA_SHA_256: u32 = 0x0600_0609;
    /// `PSA_ALG_DETERMINISTIC_ECDSA(PSA_ALG_SHA_256)`
    pub const DETERMINISTIC_ECDSA_SHA_256: u32 = 0x0600_0709;
    pub const PURE_EDDSA: u32 = 0x0600_0800;
    pub const GCM: u32 = 0x0550_0200;
    pub const CHACHA20_POLY1305: u32 = 0x0510_0500;
}

/// PSA's `psa_key_usage_t`.
pub mod usage {
    pub const EXPORT: u32 = 0x0000_0001;
    pub const ENCRYPT: u32 = 0x0000_0100;
    pub const DECRYPT: u32 = 0x0000_0200;
    pub const SIGN_MESSAGE: u32 = 0x0000_0400;
    pub const VERIFY_MESSAGE: u32 = 0x0000_0800;
    pub const SIGN_HASH: u32 = 0x0000_1000;
    pub const VERIFY_HASH: u32 = 0x0000_2000;
}

/// PSA's `psa_key_lifetime_t`, of the local location.
pub mod lifetime {
    pub const VOLATILE: u32 = 0;
    pub const PERSISTENT: u32 = 1;
}

/// PSA's ranges of `psa_key_id_t`: the application's, which persistent keys are given, and the
/// implementation's, which volatile keys get.
pub mod key_id {
    pub const USER_MIN: u32 = 0x0000_0001;
    pub const USER_MAX: u32 = 0x3fff_ffff;
    pub const VENDOR_MIN: u32 = 0x4000_0000;
    pub const VENDOR_MAX: u32 = 0x7fff_ffff;
}

/// PSA's `psa_key_attributes_t`, as it crosses: 20 bytes, little-endian.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct KeyAttributes {
    pub key_type: u16,
    pub bits: u16,
    pub lifetime: u32,
    pub usage: u32,
    pub alg: u32,
    /// Chosen by the caller for a persistent key, and by the service for a volatile one.
    pub id: u32,
}

impl KeyAttributes {
    pub const BYTES: usize = 20;

    pub fn to_bytes(&self) -> [u8; Self::BYTES] {
        let mut out = [0; Self::BYTES];
        out[0..2].copy_from_slice(&self.key_type.to_le_bytes());
        out[2..4].copy_from_slice(&self.bits.to_le_bytes());
        out[4..8].copy_from_slice(&self.lifetime.to_le_bytes());
        out[8..12].copy_from_slice(&self.usage.to_le_bytes());
        out[12..16].copy_from_slice(&self.alg.to_le_bytes());
        out[16..20].copy_from_slice(&self.id.to_le_bytes());
        out
    }

    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != Self::BYTES {
            return None;
        }
        Some(Self {
            key_type: u16::from_le_bytes([bytes[0], bytes[1]]),
            bits: u16::from_le_bytes([bytes[2], bytes[3]]),
            lifetime: word(&bytes[4..8]),
            usage: word(&bytes[8..12]),
            alg: word(&bytes[12..16]),
            id: word(&bytes[16..20]),
        })
    }
}

/// Which key, and which algorithm: the first buffer of every operation on a key.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Operation {
    pub key: u32,
    pub alg: u32,
}

impl Operation {
    pub const BYTES: usize = 8;

    pub fn to_bytes(&self) -> [u8; Self::BYTES] {
        let mut out = [0; Self::BYTES];
        out[0..4].copy_from_slice(&self.key.to_le_bytes());
        out[4..8].copy_from_slice(&self.alg.to_le_bytes());
        out
    }

    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        (bytes.len() == Self::BYTES).then(|| Self {
            key: word(&bytes[0..4]),
            alg: word(&bytes[4..8]),
        })
    }
}

/// The Secure Storage API's flags.
pub mod storage_flags {
    pub const WRITE_ONCE: u32 = 1 << 0;
    pub const NO_CONFIDENTIALITY: u32 = 1 << 1;
    pub const NO_REPLAY_PROTECTION: u32 = 1 << 2;
    pub const ALL: u32 = WRITE_ONCE | NO_CONFIDENTIALITY | NO_REPLAY_PROTECTION;
}

/// The first buffer of every storage call: the UID, and the flags to set with or the offset to get
/// from.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct StorageHeader {
    pub uid: u64,
    pub word: u32,
}

impl StorageHeader {
    pub const BYTES: usize = 12;

    pub fn to_bytes(&self) -> [u8; Self::BYTES] {
        let mut out = [0; Self::BYTES];
        out[0..8].copy_from_slice(&self.uid.to_le_bytes());
        out[8..12].copy_from_slice(&self.word.to_le_bytes());
        out
    }

    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        (bytes.len() == Self::BYTES).then(|| Self {
            uid: u64::from_le_bytes(bytes[0..8].try_into().unwrap()),
            word: word(&bytes[8..12]),
        })
    }
}

/// The Secure Storage API's `psa_storage_info_t`.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct StorageInfo {
    pub capacity: u32,
    pub size: u32,
    pub flags: u32,
}

impl StorageInfo {
    pub const BYTES: usize = 12;

    pub fn to_bytes(&self) -> [u8; Self::BYTES] {
        let mut out = [0; Self::BYTES];
        out[0..4].copy_from_slice(&self.capacity.to_le_bytes());
        out[4..8].copy_from_slice(&self.size.to_le_bytes());
        out[8..12].copy_from_slice(&self.flags.to_le_bytes());
        out
    }

    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        (bytes.len() == Self::BYTES).then(|| Self {
            capacity: word(&bytes[0..4]),
            size: word(&bytes[4..8]),
            flags: word(&bytes[8..12]),
        })
    }
}

/// The challenge sizes the Attestation API allows: `PSA_INITIAL_ATTEST_CHALLENGE_SIZE_32` and on.
pub const CHALLENGE_SIZES: [usize; 3] = [32, 48, 64];

/// FF-M's client ID for every Non-secure caller: negative, as Non-secure ones are, and the same
/// for all of them, as this Secure image can't tell them apart.
pub const NONSECURE_CLIENT_ID: i32 = -1;

pub(crate) fn word(bytes: &[u8]) -> u32 {
    u32::from_le_bytes(bytes.try_into().unwrap())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_words_round_trip() {
        let control = Control {
            service: Service::ProtectedStorage as u8,
            function: storage_fn::GET,
            ins: 1,
            outs: 1,
        };
        assert_eq!(control.to_word(), 0x0311_0002);
        assert_eq!(Control::from_word(control.to_word()), control);
    }

    #[test]
    fn statuses_cross_in_the_low_word() {
        assert_eq!(Status::INVALID_SIGNATURE.to_answer(), 0xffff_ff6b);
        assert_eq!(Status::from_answer(0xffff_ff6b), Status::INVALID_SIGNATURE);
    }

    #[test]
    fn attributes_round_trip() {
        let attributes = KeyAttributes {
            key_type: key_type::ECC_KEY_PAIR_SECP_R1,
            bits: 256,
            lifetime: lifetime::PERSISTENT,
            usage: usage::SIGN_MESSAGE | usage::VERIFY_MESSAGE,
            alg: alg::ECDSA_SHA_256,
            id: 7,
        };
        assert_eq!(KeyAttributes::from_bytes(&attributes.to_bytes()), Some(attributes));
        assert_eq!(KeyAttributes::from_bytes(&[0; 19]), None);
    }
}
