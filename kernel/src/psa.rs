//! PSA's APIs, from a kernel in Non-secure state: Crypto, Internal Trusted Storage, Protected
//! Storage and Initial Attestation, each a call into the TrustZone-M Secure image, which runs the
//! service and keeps what it keeps. A key is its ID here, and what it is stays in Secure state.
//!
//! Each function is PSA's of the same name, without the prefix, answering a `Result` with PSA's
//! status as the error. They're calls through `hermes::tz`, so one thread is inside at a time, and
//! none from an interrupt handler. Which there are is Kconfig's: `PSA_CRYPTO_CLIENT`,
//! `SECURE_STORAGE`, and the Secure image's `TFM_PARTITION_*`, which the same board's
//! configuration sets for both images. See `docs/DESIGN.md` §7.40.

use crate::tz::{self, Call};
use hermes_psa::abi::Control;
pub use hermes_psa::abi::{
    IoVec, KeyAttributes, Service, Status, StorageInfo, alg, attest_fn, crypto_fn, key_id, key_type, lifetime,
    storage_flags, storage_fn, usage,
};

/// A key, by its ID: the key itself never leaves the Secure image.
pub type KeyId = u32;

/// The most one call takes in a buffer, or gives back in one.
pub use hermes_psa::abi::MAX_BUFFER;

/// One call, with buffers given as `IoVec`s, as they'll cross: for a test that has to name memory
/// it couldn't make a slice of. The Secure image checks each one, and writes back into `outs`
/// how much of each it filled.
pub fn call_vectors(service: Service, function: u8, ins: &[IoVec], outs: &mut [IoVec]) -> Status {
    let control = Control {
        service: service as u8,
        function,
        ins: ins.len(),
        outs: outs.len(),
    };
    match tz::call(
        Call::Psa,
        control.to_word(),
        ins.as_ptr() as u32,
        outs.as_mut_ptr() as u32,
    ) {
        Ok(answer) => Status::from_answer(answer),
        Err(tz::Error::InInterrupt) => Status::BAD_STATE,
        Err(_) => Status::COMMUNICATION_FAILURE,
    }
}

/// One call, with its buffers: answers how much of each `out` it filled.
#[cfg(any(
    CONFIG_PSA_CRYPTO_CLIENT,
    CONFIG_SECURE_STORAGE,
    CONFIG_TFM_PARTITION_INITIAL_ATTESTATION
))]
fn call(
    service: Service,
    function: u8,
    ins: &[&[u8]],
    outs: &mut [&mut [u8]],
) -> Result<[usize; hermes_psa::abi::MAX_IOVEC], Status> {
    use hermes_psa::abi::MAX_IOVEC;
    assert!(ins.len() <= MAX_IOVEC && outs.len() <= MAX_IOVEC);
    let in_vecs: [IoVec; MAX_IOVEC] = core::array::from_fn(|i| {
        ins.get(i).map_or(IoVec::default(), |b| IoVec {
            base: b.as_ptr() as u32,
            len: b.len() as u32,
        })
    });
    let mut out_vecs: [IoVec; MAX_IOVEC] = core::array::from_fn(|i| {
        outs.get(i).map_or(IoVec::default(), |b| IoVec {
            base: b.as_ptr() as u32,
            len: b.len() as u32,
        })
    });
    match call_vectors(service, function, &in_vecs[..ins.len()], &mut out_vecs[..outs.len()]) {
        Status::SUCCESS => Ok(core::array::from_fn(|i| {
            (out_vecs[i].len as usize).min(outs.get(i).map_or(0, |b| b.len()))
        })),
        status => Err(status),
    }
}

#[cfg(CONFIG_PSA_CRYPTO_CLIENT)]
pub mod crypto {
    //! PSA Crypto, with keys in the Secure image.
    use super::*;
    use hermes_psa::abi::Operation;

    fn crypto(function: u8, ins: &[&[u8]], outs: &mut [&mut [u8]]) -> Result<usize, Status> {
        call(Service::Crypto, function, ins, outs).map(|written| written[0])
    }

    fn op(key: KeyId, alg: u32) -> [u8; Operation::BYTES] {
        Operation { key, alg }.to_bytes()
    }

    pub fn import_key(attributes: &KeyAttributes, data: &[u8]) -> Result<KeyId, Status> {
        let mut id = [0; 4];
        crypto(crypto_fn::IMPORT_KEY, &[&attributes.to_bytes(), data], &mut [&mut id])?;
        Ok(u32::from_le_bytes(id))
    }

    pub fn generate_key(attributes: &KeyAttributes) -> Result<KeyId, Status> {
        let mut id = [0; 4];
        crypto(crypto_fn::GENERATE_KEY, &[&attributes.to_bytes()], &mut [&mut id])?;
        Ok(u32::from_le_bytes(id))
    }

    pub fn destroy_key(key: KeyId) -> Result<(), Status> {
        crypto(crypto_fn::DESTROY_KEY, &[&key.to_le_bytes()], &mut []).map(|_| ())
    }

    pub fn get_key_attributes(key: KeyId) -> Result<KeyAttributes, Status> {
        let mut bytes = [0; KeyAttributes::BYTES];
        crypto(crypto_fn::GET_KEY_ATTRIBUTES, &[&key.to_le_bytes()], &mut [&mut bytes])?;
        KeyAttributes::from_bytes(&bytes).ok_or(Status::COMMUNICATION_FAILURE)
    }

    /// The key itself: refused for any key with a secret in it.
    pub fn export_key(key: KeyId, out: &mut [u8]) -> Result<usize, Status> {
        crypto(crypto_fn::EXPORT_KEY, &[&key.to_le_bytes()], &mut [out])
    }

    pub fn export_public_key(key: KeyId, out: &mut [u8]) -> Result<usize, Status> {
        crypto(crypto_fn::EXPORT_PUBLIC_KEY, &[&key.to_le_bytes()], &mut [out])
    }

    pub fn sign_message(key: KeyId, alg: u32, message: &[u8], signature: &mut [u8]) -> Result<usize, Status> {
        crypto(crypto_fn::SIGN_MESSAGE, &[&op(key, alg), message], &mut [signature])
    }

    pub fn verify_message(key: KeyId, alg: u32, message: &[u8], signature: &[u8]) -> Result<(), Status> {
        crypto(crypto_fn::VERIFY_MESSAGE, &[&op(key, alg), message, signature], &mut []).map(|_| ())
    }

    pub fn sign_hash(key: KeyId, alg: u32, hash: &[u8], signature: &mut [u8]) -> Result<usize, Status> {
        crypto(crypto_fn::SIGN_HASH, &[&op(key, alg), hash], &mut [signature])
    }

    pub fn verify_hash(key: KeyId, alg: u32, hash: &[u8], signature: &[u8]) -> Result<(), Status> {
        crypto(crypto_fn::VERIFY_HASH, &[&op(key, alg), hash, signature], &mut []).map(|_| ())
    }

    /// Answers the ciphertext then the tag, in `out`.
    pub fn aead_encrypt(
        key: KeyId,
        alg: u32,
        nonce: &[u8],
        ad: &[u8],
        plaintext: &[u8],
        out: &mut [u8],
    ) -> Result<usize, Status> {
        crypto(
            crypto_fn::AEAD_ENCRYPT,
            &[&op(key, alg), nonce, ad, plaintext],
            &mut [out],
        )
    }

    /// From the ciphertext then the tag, answers the plaintext, in `out`.
    pub fn aead_decrypt(
        key: KeyId,
        alg: u32,
        nonce: &[u8],
        ad: &[u8],
        sealed: &[u8],
        out: &mut [u8],
    ) -> Result<usize, Status> {
        crypto(crypto_fn::AEAD_DECRYPT, &[&op(key, alg), nonce, ad, sealed], &mut [out])
    }

    pub fn hash_compute(alg: u32, input: &[u8], out: &mut [u8]) -> Result<usize, Status> {
        crypto(crypto_fn::HASH_COMPUTE, &[&op(0, alg), input], &mut [out])
    }

    /// Fills `out`, a call per `MAX_BUFFER` of it.
    pub fn generate_random(out: &mut [u8]) -> Result<(), Status> {
        for chunk in out.chunks_mut(MAX_BUFFER) {
            crypto(crypto_fn::GENERATE_RANDOM, &[], &mut [chunk])?;
        }
        Ok(())
    }
}

/// PSA's Secure Storage API, the same for either store.
#[cfg(CONFIG_SECURE_STORAGE)]
macro_rules! storage_api {
    ($service:expr) => {
        use super::*;
        use hermes_psa::abi::StorageHeader;

        fn header(uid: u64, word: u32) -> [u8; StorageHeader::BYTES] {
            StorageHeader { uid, word }.to_bytes()
        }

        /// Stores `data` under `uid`, with `flags` from `storage_flags`.
        pub fn set(uid: u64, data: &[u8], flags: u32) -> Result<(), Status> {
            call($service, storage_fn::SET, &[&header(uid, flags), data], &mut []).map(|_| ())
        }

        /// Copies out what's under `uid`, from `offset`, as much as `out` holds: answers how much.
        pub fn get(uid: u64, offset: usize, out: &mut [u8]) -> Result<usize, Status> {
            call(
                $service,
                storage_fn::GET,
                &[&header(uid, offset as u32)],
                &mut [out],
            )
            .map(|w| w[0])
        }

        pub fn get_info(uid: u64) -> Result<StorageInfo, Status> {
            let mut bytes = [0; StorageInfo::BYTES];
            call(
                $service,
                storage_fn::GET_INFO,
                &[&header(uid, 0)],
                &mut [&mut bytes],
            )?;
            StorageInfo::from_bytes(&bytes).ok_or(Status::COMMUNICATION_FAILURE)
        }

        pub fn remove(uid: u64) -> Result<(), Status> {
            call($service, storage_fn::REMOVE, &[&header(uid, 0)], &mut []).map(|_| ())
        }
    };
}

#[cfg(all(CONFIG_SECURE_STORAGE, CONFIG_TFM_PARTITION_INTERNAL_TRUSTED_STORAGE))]
pub mod its {
    //! Internal Trusted Storage: kept as it is, in memory only Secure state reaches.
    storage_api!(Service::InternalTrustedStorage);
}

#[cfg(all(CONFIG_SECURE_STORAGE, CONFIG_TFM_PARTITION_PROTECTED_STORAGE))]
pub mod ps {
    //! Protected Storage: encrypted and authenticated by the Secure image, on memory anyone may
    //! reach, `tfm_ps_partition`, with a rollback counter in Internal Trusted Storage.
    storage_api!(Service::ProtectedStorage);
}

#[cfg(CONFIG_TFM_PARTITION_INITIAL_ATTESTATION)]
pub mod initial_attestation {
    //! Initial Attestation: a token for a challenge, signed by the Secure image.
    use super::*;

    /// The token for `challenge`, of 32, 48 or 64 bytes, into `out`: answers its length.
    pub fn get_token(challenge: &[u8], out: &mut [u8]) -> Result<usize, Status> {
        call(
            Service::InitialAttestation,
            attest_fn::GET_TOKEN,
            &[challenge],
            &mut [out],
        )
        .map(|w| w[0])
    }

    /// How long the token for a challenge of `challenge_size` bytes is.
    pub fn get_token_size(challenge_size: usize) -> Result<usize, Status> {
        let mut size = [0; 4];
        call(
            Service::InitialAttestation,
            attest_fn::GET_TOKEN_SIZE,
            &[&(challenge_size as u32).to_le_bytes()],
            &mut [&mut size],
        )?;
        Ok(u32::from_le_bytes(size) as usize)
    }
}
