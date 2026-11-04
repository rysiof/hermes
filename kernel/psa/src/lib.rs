//! PSA's secure services, as the TrustZone-M Secure image runs them: Crypto, Internal Trusted
//! Storage, Protected Storage and Initial Attestation, and the ABI the Non-secure side calls them
//! by.
//!
//! This is the services' logic alone, over memory it's handed: it reads no hardware, has no unsafe
//! code and sees no Kconfig, so all of it runs on the host. The Secure image checks the caller's
//! buffers, copies them in, calls [`Services::dispatch`] and copies out what it answers; it also
//! says which services there are, by its Kconfig. Calls are in FF-M's SFN model: a service is a
//! function called on the caller's own thread, in the Secure image's one call stack, not a
//! partition of its own waiting for messages. See `docs/DESIGN.md` §7.40.
#![no_std]
#![forbid(unsafe_code)]

pub mod abi;
pub mod attest;
pub mod cbor;
pub mod crypto;
pub mod its;
pub mod ps;

use abi::{
    Control, KeyAttributes, MAX_IOVEC, Operation, Service, Status, StorageHeader, attest_fn, crypto_fn, storage_fn,
};
use hermes_crypto::drbg::HmacDrbg;

/// Which services this Secure image has.
#[derive(Clone, Copy, Debug)]
pub struct Partitions {
    pub crypto: bool,
    pub its: bool,
    pub ps: bool,
    pub attestation: bool,
}

pub struct Services<'a, M: ps::Medium> {
    rng: HmacDrbg,
    keys: Option<crypto::KeyStore>,
    its: Option<its::Its<'a>>,
    opened: Option<its::Opened>,
    ps: Option<ps::Ps<M>>,
    attestation: Option<attest::Identity>,
}

/// What a call answers: how much of each `out` buffer it filled.
pub type Written = [usize; MAX_IOVEC];

fn shape(ins: &[&[u8]], want_in: usize, outs: &[&mut [u8]], want_out: usize) -> Result<(), Status> {
    if ins.len() != want_in || outs.len() != want_out {
        return Err(Status::PROGRAMMER_ERROR);
    }
    Ok(())
}

fn one(len: usize) -> Written {
    let mut written = [0; MAX_IOVEC];
    written[0] = len;
    written
}

const NOTHING: Written = [0; MAX_IOVEC];

impl<'a, M: ps::Medium> Services<'a, M> {
    /// The services, seeded from `entropy`. ITS is in `its_image`, if it's here, and PS on
    /// `ps_medium`, if that is; PS needs ITS, for its key and its counters.
    pub fn new(
        entropy: &[u8; 48],
        partitions: Partitions,
        its_image: Option<&'a mut its::Image>,
        ps_medium: Option<M>,
    ) -> Self {
        let mut rng = HmacDrbg::new(
            &entropy[..32],
            &entropy[32..],
            b"hermes psa services",
            hermes_crypto::drbg::MAX_RESEED_INTERVAL,
        )
        .expect("32 bytes of entropy are enough");
        let (its, opened) = match its_image.filter(|_| partitions.its) {
            Some(image) => {
                let mut huk = [0; 32];
                rng.generate(&mut huk, b"hardware unique key")
                    .expect("the generator is new");
                let (its, opened) = its::Its::open(image, &huk);
                zeroize::Zeroize::zeroize(&mut huk);
                (Some(its), Some(opened))
            }
            None => (None, None),
        };
        let ps = match (&its, ps_medium) {
            (Some(its), Some(medium)) if partitions.ps => Some(ps::Ps::new(medium, its.huk())),
            _ => None,
        };
        Self {
            rng,
            keys: partitions.crypto.then(|| crypto::KeyStore::new(its.is_some())),
            its,
            opened,
            ps,
            attestation: None,
        }
    }

    /// The store ITS was in, for services started again on it, as after a reset.
    pub fn into_its_image(self) -> Option<&'a mut its::Image> {
        self.its.map(its::Its::into_image)
    }

    /// How ITS came up, if there is one.
    pub fn its_opened(&self) -> Option<its::Opened> {
        self.opened
    }

    /// Random bytes from the services' generator, for what the Secure image needs itself.
    pub fn random(&mut self, out: &mut [u8]) -> Result<(), Status> {
        self.rng
            .generate(out, b"secure image")
            .map_err(|_| Status::INSUFFICIENT_ENTROPY)
    }

    /// Starts attestation, with what's been measured, if this image has it.
    pub fn set_attestation(&mut self, identity: attest::Identity) {
        self.attestation = Some(identity);
    }

    /// One call from `client_id`, with its buffers already copied into Secure memory, to whichever
    /// service it names. The Secure image calls each service's own function instead, for those its
    /// Kconfig has, so that the others aren't built.
    pub fn dispatch(
        &mut self,
        client_id: i32,
        control: Control,
        ins: &[&[u8]],
        outs: &mut [&mut [u8]],
    ) -> Result<Written, Status> {
        match Service::from_u8(control.service) {
            Some(Service::Crypto) => self.crypto(control.function, ins, outs),
            Some(Service::InternalTrustedStorage) => self.its(client_id, control.function, ins, outs),
            Some(Service::ProtectedStorage) => self.ps(control.function, ins, outs),
            Some(Service::InitialAttestation) => self.attest(client_id, control.function, ins, outs),
            None => Err(Status::CONNECTION_REFUSED),
        }
    }

    /// A call to the crypto service.
    pub fn crypto(&mut self, function: u8, ins: &[&[u8]], outs: &mut [&mut [u8]]) -> Result<Written, Status> {
        let keys = self.keys.as_mut().ok_or(Status::CONNECTION_REFUSED)?;
        let its = self.its.as_mut();
        let id = |bytes: &[u8]| {
            <[u8; 4]>::try_from(bytes)
                .map(u32::from_le_bytes)
                .map_err(|_| Status::INVALID_ARGUMENT)
        };
        let attributes = |bytes: &[u8]| KeyAttributes::from_bytes(bytes).ok_or(Status::INVALID_ARGUMENT);
        let operation = |bytes: &[u8]| Operation::from_bytes(bytes).ok_or(Status::INVALID_ARGUMENT);
        match function {
            crypto_fn::IMPORT_KEY => {
                shape(ins, 2, outs, 1)?;
                let key = keys.import(its, attributes(ins[0])?, ins[1])?;
                put_word(outs, key)
            }
            crypto_fn::GENERATE_KEY => {
                shape(ins, 1, outs, 1)?;
                let key = keys.generate(its, &mut self.rng, attributes(ins[0])?)?;
                put_word(outs, key)
            }
            crypto_fn::DESTROY_KEY => {
                shape(ins, 1, outs, 0)?;
                keys.destroy(its, id(ins[0])?).map(|_| NOTHING)
            }
            crypto_fn::GET_KEY_ATTRIBUTES => {
                shape(ins, 1, outs, 1)?;
                let bytes = keys.attributes(its.as_deref(), id(ins[0])?)?.to_bytes();
                put(outs, &bytes)
            }
            crypto_fn::EXPORT_KEY => {
                shape(ins, 1, outs, 1)?;
                keys.export(its.as_deref(), id(ins[0])?, outs[0]).map(one)
            }
            crypto_fn::EXPORT_PUBLIC_KEY => {
                shape(ins, 1, outs, 1)?;
                keys.export_public(its.as_deref(), id(ins[0])?, outs[0]).map(one)
            }
            crypto_fn::SIGN_MESSAGE | crypto_fn::SIGN_HASH => {
                shape(ins, 2, outs, 1)?;
                let op = operation(ins[0])?;
                keys.sign(
                    its.as_deref(),
                    op.key,
                    op.alg,
                    ins[1],
                    function == crypto_fn::SIGN_HASH,
                    outs[0],
                )
                .map(one)
            }
            crypto_fn::VERIFY_MESSAGE | crypto_fn::VERIFY_HASH => {
                shape(ins, 3, outs, 0)?;
                let op = operation(ins[0])?;
                keys.verify(
                    its.as_deref(),
                    op.key,
                    op.alg,
                    ins[1],
                    function == crypto_fn::VERIFY_HASH,
                    ins[2],
                )
                .map(|_| NOTHING)
            }
            crypto_fn::AEAD_ENCRYPT | crypto_fn::AEAD_DECRYPT => {
                shape(ins, 4, outs, 1)?;
                let op = operation(ins[0])?;
                let its = its.as_deref();
                if function == crypto_fn::AEAD_ENCRYPT {
                    keys.aead_encrypt(its, op, ins[1], ins[2], ins[3], outs[0])
                } else {
                    keys.aead_decrypt(its, op, ins[1], ins[2], ins[3], outs[0])
                }
                .map(one)
            }
            crypto_fn::HASH_COMPUTE => {
                shape(ins, 2, outs, 1)?;
                crypto::hash_compute(operation(ins[0])?.alg, ins[1], outs[0]).map(one)
            }
            crypto_fn::GENERATE_RANDOM => {
                shape(ins, 0, outs, 1)?;
                self.rng
                    .generate(outs[0], b"psa_generate_random")
                    .map_err(|_| Status::INSUFFICIENT_ENTROPY)?;
                Ok(one(outs[0].len()))
            }
            _ => Err(Status::NOT_SUPPORTED),
        }
    }

    /// A call to Internal Trusted Storage, whose items are `client_id`'s own.
    pub fn its(
        &mut self,
        client_id: i32,
        function: u8,
        ins: &[&[u8]],
        outs: &mut [&mut [u8]],
    ) -> Result<Written, Status> {
        let its = self.its.as_mut().ok_or(Status::CONNECTION_REFUSED)?;
        let header =
            StorageHeader::from_bytes(ins.first().ok_or(Status::PROGRAMMER_ERROR)?).ok_or(Status::INVALID_ARGUMENT)?;
        match function {
            storage_fn::SET => {
                shape(ins, 2, outs, 0)?;
                its.set(client_id, header.uid, header.word, ins[1]).map(|_| NOTHING)
            }
            storage_fn::GET => {
                shape(ins, 1, outs, 1)?;
                its.get(client_id, header.uid, header.word as usize, outs[0]).map(one)
            }
            storage_fn::GET_INFO => {
                shape(ins, 1, outs, 1)?;
                put(outs, &its.info(client_id, header.uid)?.to_bytes())
            }
            storage_fn::REMOVE => {
                shape(ins, 1, outs, 0)?;
                its.remove(client_id, header.uid).map(|_| NOTHING)
            }
            _ => Err(Status::NOT_SUPPORTED),
        }
    }

    /// A call to Protected Storage, whose items are all the Non-secure client's.
    pub fn ps(&mut self, function: u8, ins: &[&[u8]], outs: &mut [&mut [u8]]) -> Result<Written, Status> {
        let ps = self.ps.as_mut().ok_or(Status::CONNECTION_REFUSED)?;
        let its = self.its.as_mut().ok_or(Status::CONNECTION_REFUSED)?;
        let header =
            StorageHeader::from_bytes(ins.first().ok_or(Status::PROGRAMMER_ERROR)?).ok_or(Status::INVALID_ARGUMENT)?;
        match function {
            storage_fn::SET => {
                shape(ins, 2, outs, 0)?;
                ps.set(its, &mut self.rng, header.uid, header.word, ins[1])
                    .map(|_| NOTHING)
            }
            storage_fn::GET => {
                shape(ins, 1, outs, 1)?;
                ps.get(its, header.uid, header.word as usize, outs[0]).map(one)
            }
            storage_fn::GET_INFO => {
                shape(ins, 1, outs, 1)?;
                put(outs, &ps.info(its, header.uid)?.to_bytes())
            }
            storage_fn::REMOVE => {
                shape(ins, 1, outs, 0)?;
                ps.remove(its, header.uid).map(|_| NOTHING)
            }
            _ => Err(Status::NOT_SUPPORTED),
        }
    }

    /// A call to Initial Attestation, for `client_id`, which the token names.
    pub fn attest(
        &mut self,
        client_id: i32,
        function: u8,
        ins: &[&[u8]],
        outs: &mut [&mut [u8]],
    ) -> Result<Written, Status> {
        let identity = self.attestation.as_ref().ok_or(Status::CONNECTION_REFUSED)?;
        match function {
            attest_fn::GET_TOKEN => {
                shape(ins, 1, outs, 1)?;
                identity.token(client_id, ins[0], outs[0]).map(one)
            }
            attest_fn::GET_TOKEN_SIZE => {
                shape(ins, 1, outs, 1)?;
                let size: [u8; 4] = ins[0].try_into().map_err(|_| Status::INVALID_ARGUMENT)?;
                let size = identity.token_size(u32::from_le_bytes(size) as usize)?;
                put_word(outs, size as u32)
            }
            _ => Err(Status::NOT_SUPPORTED),
        }
    }
}

fn put(outs: &mut [&mut [u8]], bytes: &[u8]) -> Result<Written, Status> {
    outs[0]
        .get_mut(..bytes.len())
        .ok_or(Status::BUFFER_TOO_SMALL)?
        .copy_from_slice(bytes);
    Ok(one(bytes.len()))
}

fn put_word(outs: &mut [&mut [u8]], word: u32) -> Result<Written, Status> {
    put(outs, &word.to_le_bytes())
}

#[cfg(test)]
mod tests;
