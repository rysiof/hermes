//! PSA Crypto, with keys that stay here: the caller has a key's ID, and asks for what's done with
//! it. A key's policy, its usage flags and its one algorithm, is checked on every use.
//!
//! Volatile keys are in this service's memory and gone at reset; persistent ones are in Internal
//! Trusted Storage, under their ID, and survive it. No key with a secret in it may be exported:
//! `EXPORT` usage is refused when one is made, so `export_key` gives out only public keys, and
//! every key pair's public half by `export_public_key`.

use crate::abi::{KeyAttributes, Operation, Status, alg, key_id, key_type, lifetime, usage};
use crate::its::{Its, OWNER_KEYS};
use hermes_crypto::aead::{Aead, Aes128Gcm, Aes256Gcm, ChaCha20Poly1305, NONCE_LEN, TAG_LEN};
use hermes_crypto::drbg::HmacDrbg;
use hermes_crypto::{ed25519, hash, p256};
use zeroize::Zeroize;

/// The most volatile keys at once.
pub const VOLATILE_KEYS: usize = 16;
/// The longest key: an uncompressed P-256 public key.
const MAX_MATERIAL: usize = 65;

#[derive(Clone)]
pub struct Key {
    attributes: KeyAttributes,
    material: [u8; MAX_MATERIAL],
    len: usize,
}

impl Drop for Key {
    fn drop(&mut self) {
        self.material.zeroize();
    }
}

impl Key {
    fn material(&self) -> &[u8] {
        &self.material[..self.len]
    }

    fn to_record(&self, out: &mut [u8; KeyAttributes::BYTES + MAX_MATERIAL]) -> usize {
        out[..KeyAttributes::BYTES].copy_from_slice(&self.attributes.to_bytes());
        out[KeyAttributes::BYTES..KeyAttributes::BYTES + self.len].copy_from_slice(self.material());
        KeyAttributes::BYTES + self.len
    }

    fn from_record(record: &[u8]) -> Option<Self> {
        let attributes = KeyAttributes::from_bytes(record.get(..KeyAttributes::BYTES)?)?;
        let material = &record[KeyAttributes::BYTES..];
        let mut key = Self {
            attributes,
            material: [0; MAX_MATERIAL],
            len: material.len(),
        };
        key.material.get_mut(..material.len())?.copy_from_slice(material);
        Some(key)
    }
}

/// What each type of key is: its one size, and the algorithms it may have.
fn check_type(attributes: &KeyAttributes, len: usize) -> Result<(), Status> {
    let (bits, bytes, algs): (u16, usize, &[u32]) = match attributes.key_type {
        key_type::ECC_KEY_PAIR_SECP_R1 => (256, 32, &[alg::ECDSA_SHA_256, alg::DETERMINISTIC_ECDSA_SHA_256]),
        key_type::ECC_PUBLIC_KEY_SECP_R1 => (256, 65, &[alg::ECDSA_SHA_256, alg::DETERMINISTIC_ECDSA_SHA_256]),
        key_type::ECC_KEY_PAIR_TWISTED_EDWARDS => (255, 32, &[alg::PURE_EDDSA]),
        key_type::ECC_PUBLIC_KEY_TWISTED_EDWARDS => (255, 32, &[alg::PURE_EDDSA]),
        key_type::AES if len == 16 || attributes.bits == 128 => (128, 16, &[alg::GCM]),
        key_type::AES => (256, 32, &[alg::GCM]),
        key_type::CHACHA20 => (256, 32, &[alg::CHACHA20_POLY1305]),
        _ => return Err(Status::NOT_SUPPORTED),
    };
    if attributes.bits != 0 && attributes.bits != bits {
        return Err(Status::NOT_SUPPORTED);
    }
    if len != bytes {
        return Err(Status::INVALID_ARGUMENT);
    }
    if !algs.contains(&attributes.alg) {
        return Err(Status::NOT_SUPPORTED);
    }
    Ok(())
}

fn key_bits(attributes: &KeyAttributes, len: usize) -> u16 {
    match attributes.key_type {
        key_type::ECC_KEY_PAIR_SECP_R1 | key_type::ECC_PUBLIC_KEY_SECP_R1 => 256,
        key_type::ECC_KEY_PAIR_TWISTED_EDWARDS | key_type::ECC_PUBLIC_KEY_TWISTED_EDWARDS => 255,
        _ => len as u16 * 8,
    }
}

/// Whether `material` is a key of its type: a P-256 scalar in range, or a point on the curve.
fn check_material(attributes: &KeyAttributes, material: &[u8]) -> Result<(), Status> {
    let valid = match attributes.key_type {
        key_type::ECC_KEY_PAIR_SECP_R1 => p256::SigningKey::from_secret(material.try_into().unwrap()).is_ok(),
        key_type::ECC_PUBLIC_KEY_SECP_R1 => material[0] == 4 && p256::is_valid_key(material),
        _ => true,
    };
    if valid { Ok(()) } else { Err(Status::INVALID_ARGUMENT) }
}

pub struct KeyStore {
    volatile: [Option<Key>; VOLATILE_KEYS],
    next_volatile: u32,
    /// Whether there's Internal Trusted Storage to keep persistent keys in.
    persistent: bool,
}

impl KeyStore {
    pub const fn new(persistent: bool) -> Self {
        Self {
            volatile: [const { None }; VOLATILE_KEYS],
            next_volatile: key_id::VENDOR_MIN,
            persistent,
        }
    }

    fn add(&mut self, its: Option<&mut Its>, mut attributes: KeyAttributes, material: &[u8]) -> Result<u32, Status> {
        if !key_type::is_public(attributes.key_type) && attributes.usage & usage::EXPORT != 0 {
            // A secret never leaves Secure state, so nothing that has one is made exportable.
            return Err(Status::NOT_PERMITTED);
        }
        check_type(&attributes, material.len())?;
        check_material(&attributes, material)?;
        attributes.bits = key_bits(&attributes, material.len());
        let mut key = Key {
            attributes,
            material: [0; MAX_MATERIAL],
            len: material.len(),
        };
        key.material[..material.len()].copy_from_slice(material);
        match attributes.lifetime {
            lifetime::VOLATILE => {
                if attributes.id != 0 {
                    return Err(Status::INVALID_ARGUMENT);
                }
                let slot = self
                    .volatile
                    .iter()
                    .position(Option::is_none)
                    .ok_or(Status::INSUFFICIENT_MEMORY)?;
                let id = self.next_volatile;
                self.next_volatile = if id == key_id::VENDOR_MAX {
                    key_id::VENDOR_MIN
                } else {
                    id + 1
                };
                key.attributes.id = id;
                self.volatile[slot] = Some(key);
                Ok(id)
            }
            lifetime::PERSISTENT => {
                let its = its.filter(|_| self.persistent).ok_or(Status::NOT_SUPPORTED)?;
                let id = attributes.id;
                if !(key_id::USER_MIN..=key_id::USER_MAX).contains(&id) {
                    return Err(Status::INVALID_ARGUMENT);
                }
                if its.info(OWNER_KEYS, id.into()).is_ok() {
                    return Err(Status::ALREADY_EXISTS);
                }
                let mut record = [0; KeyAttributes::BYTES + MAX_MATERIAL];
                let len = key.to_record(&mut record);
                let result = its.set(OWNER_KEYS, id.into(), 0, &record[..len]);
                record.zeroize();
                result.map(|_| id)
            }
            _ => Err(Status::NOT_SUPPORTED),
        }
    }

    /// The key `id`, from memory or from storage.
    fn get(&self, its: Option<&Its>, id: u32) -> Result<Key, Status> {
        if let Some(key) = self.volatile.iter().flatten().find(|k| k.attributes.id == id) {
            return Ok(key.clone());
        }
        let its = its.filter(|_| self.persistent && (key_id::USER_MIN..=key_id::USER_MAX).contains(&id));
        let its = its.ok_or(Status::INVALID_HANDLE)?;
        let mut record = [0; KeyAttributes::BYTES + MAX_MATERIAL];
        let len = its.get(OWNER_KEYS, id.into(), 0, &mut record).map_err(|e| match e {
            Status::DOES_NOT_EXIST => Status::INVALID_HANDLE,
            e => e,
        })?;
        let key = Key::from_record(&record[..len]).ok_or(Status::DATA_CORRUPT);
        record.zeroize();
        key
    }

    pub fn import(&mut self, its: Option<&mut Its>, attributes: KeyAttributes, data: &[u8]) -> Result<u32, Status> {
        self.add(its, attributes, data)
    }

    pub fn generate(
        &mut self,
        its: Option<&mut Its>,
        rng: &mut HmacDrbg,
        attributes: KeyAttributes,
    ) -> Result<u32, Status> {
        if key_type::is_public(attributes.key_type) {
            return Err(Status::INVALID_ARGUMENT);
        }
        let len = match (attributes.key_type, attributes.bits) {
            (key_type::AES, 128) => 16,
            _ => 32,
        };
        let mut material = [0; 32];
        // A P-256 scalar has to be below the group's order: the chance it isn't is 2^-32.
        for _ in 0..8 {
            rng.generate(&mut material[..len], b"generate_key")
                .map_err(|_| Status::INSUFFICIENT_ENTROPY)?;
            if check_material(&attributes, &material[..len]).is_ok() {
                break;
            }
        }
        let result = self.add(its, attributes, &material[..len]);
        material.zeroize();
        result
    }

    pub fn destroy(&mut self, its: Option<&mut Its>, id: u32) -> Result<(), Status> {
        if let Some(slot) = self
            .volatile
            .iter_mut()
            .find(|k| k.as_ref().is_some_and(|k| k.attributes.id == id))
        {
            *slot = None;
            return Ok(());
        }
        let its = its.filter(|_| self.persistent && (key_id::USER_MIN..=key_id::USER_MAX).contains(&id));
        let its = its.ok_or(Status::INVALID_HANDLE)?;
        its.remove(OWNER_KEYS, id.into()).map_err(|e| match e {
            Status::DOES_NOT_EXIST => Status::INVALID_HANDLE,
            e => e,
        })
    }

    pub fn attributes(&self, its: Option<&Its>, id: u32) -> Result<KeyAttributes, Status> {
        self.get(its, id).map(|k| k.attributes)
    }

    /// The key itself, if its policy allows: only a public key's, as no secret's is exportable.
    pub fn export(&self, its: Option<&Its>, id: u32, out: &mut [u8]) -> Result<usize, Status> {
        let key = self.get(its, id)?;
        if !key_type::is_public(key.attributes.key_type) && key.attributes.usage & usage::EXPORT == 0 {
            return Err(Status::NOT_PERMITTED);
        }
        let material = key.material();
        out.get_mut(..material.len())
            .ok_or(Status::BUFFER_TOO_SMALL)?
            .copy_from_slice(material);
        Ok(material.len())
    }

    /// A key pair's public half, or a public key, as PSA writes it: SEC 1 uncompressed for P-256,
    /// and the 32 bytes of RFC 8032 for Ed25519.
    pub fn export_public(&self, its: Option<&Its>, id: u32, out: &mut [u8]) -> Result<usize, Status> {
        let key = self.get(its, id)?;
        let mut public = [0; MAX_MATERIAL];
        let len = public_of(&key, &mut public)?;
        out.get_mut(..len)
            .ok_or(Status::BUFFER_TOO_SMALL)?
            .copy_from_slice(&public[..len]);
        Ok(len)
    }

    /// Signs `input`, which is the message, or with `hash` set, its SHA-256.
    pub fn sign(
        &self,
        its: Option<&Its>,
        id: u32,
        algorithm: u32,
        input: &[u8],
        hash: bool,
        out: &mut [u8],
    ) -> Result<usize, Status> {
        let key = self.get(its, id)?;
        permitted(
            &key,
            algorithm,
            if hash { usage::SIGN_HASH } else { usage::SIGN_MESSAGE },
        )?;
        let out = out.get_mut(..64).ok_or(Status::BUFFER_TOO_SMALL)?;
        match key.attributes.key_type {
            key_type::ECC_KEY_PAIR_SECP_R1 => {
                let signer = p256::SigningKey::from_secret(key.material().try_into().unwrap())
                    .map_err(|_| Status::DATA_CORRUPT)?;
                let signature = if hash {
                    if input.len() != 32 {
                        return Err(Status::INVALID_ARGUMENT);
                    }
                    signer.sign_digest(input).map_err(|_| Status::INVALID_ARGUMENT)?
                } else {
                    signer.sign_sha256(input)
                };
                out.copy_from_slice(&signature);
            }
            key_type::ECC_KEY_PAIR_TWISTED_EDWARDS if !hash => {
                let signer = ed25519::SigningKey::from_seed(key.material().try_into().unwrap());
                out.copy_from_slice(&signer.sign(input));
            }
            key_type::ECC_KEY_PAIR_TWISTED_EDWARDS => return Err(Status::NOT_PERMITTED),
            _ => return Err(Status::INVALID_ARGUMENT),
        }
        Ok(64)
    }

    pub fn verify(
        &self,
        its: Option<&Its>,
        id: u32,
        algorithm: u32,
        input: &[u8],
        hash: bool,
        signature: &[u8],
    ) -> Result<(), Status> {
        let key = self.get(its, id)?;
        permitted(
            &key,
            algorithm,
            if hash {
                usage::VERIFY_HASH
            } else {
                usage::VERIFY_MESSAGE
            },
        )?;
        let mut public = [0; MAX_MATERIAL];
        let len = public_of(&key, &mut public)?;
        let public = &public[..len];
        let good = match key.attributes.key_type {
            key_type::ECC_KEY_PAIR_SECP_R1 | key_type::ECC_PUBLIC_KEY_SECP_R1 => {
                if hash && input.len() != 32 {
                    return Err(Status::INVALID_ARGUMENT);
                }
                let check = if hash { p256::verify_digest } else { p256::verify_sha256 };
                signature.len() == 64 && check(public, input, signature, p256::Encoding::Fixed).is_ok()
            }
            _ if hash => return Err(Status::NOT_PERMITTED),
            _ => match <&[u8; 64]>::try_from(signature) {
                Ok(signature) => ed25519::verify(public.try_into().unwrap(), input, signature).is_ok(),
                Err(_) => false,
            },
        };
        if good { Ok(()) } else { Err(Status::INVALID_SIGNATURE) }
    }

    /// Seals `data` with the additional data `ad`: answers the ciphertext, then the tag.
    pub fn aead_encrypt(
        &self,
        its: Option<&Its>,
        op: Operation,
        nonce: &[u8],
        ad: &[u8],
        data: &[u8],
        out: &mut [u8],
    ) -> Result<usize, Status> {
        let key = self.get(its, op.key)?;
        permitted(&key, op.alg, usage::ENCRYPT)?;
        let nonce: &[u8; NONCE_LEN] = nonce.try_into().map_err(|_| Status::INVALID_ARGUMENT)?;
        let out = out.get_mut(..data.len() + TAG_LEN).ok_or(Status::BUFFER_TOO_SMALL)?;
        let (text, tag_out) = out.split_at_mut(data.len());
        text.copy_from_slice(data);
        let tag = cipher(&key)?.seal(nonce, ad, text);
        tag_out.copy_from_slice(&tag);
        Ok(data.len() + TAG_LEN)
    }

    /// Opens ciphertext then tag, and answers the plaintext, or `INVALID_SIGNATURE`.
    pub fn aead_decrypt(
        &self,
        its: Option<&Its>,
        op: Operation,
        nonce: &[u8],
        ad: &[u8],
        sealed: &[u8],
        out: &mut [u8],
    ) -> Result<usize, Status> {
        let key = self.get(its, op.key)?;
        permitted(&key, op.alg, usage::DECRYPT)?;
        let nonce: &[u8; NONCE_LEN] = nonce.try_into().map_err(|_| Status::INVALID_ARGUMENT)?;
        let len = sealed.len().checked_sub(TAG_LEN).ok_or(Status::INVALID_SIGNATURE)?;
        let (text, tag) = sealed.split_at(len);
        let out = out.get_mut(..len).ok_or(Status::BUFFER_TOO_SMALL)?;
        out.copy_from_slice(text);
        cipher(&key)?
            .open(nonce, ad, out, tag.try_into().unwrap())
            .map_err(|_| Status::INVALID_SIGNATURE)?;
        Ok(len)
    }
}

/// Whether the key's policy allows `algorithm` for `wanted`. ECDSA's two ways of choosing `k` make
/// signatures that verify the same, so either policy verifies both.
fn permitted(key: &Key, algorithm: u32, wanted: u32) -> Result<(), Status> {
    let ecdsa = [alg::ECDSA_SHA_256, alg::DETERMINISTIC_ECDSA_SHA_256];
    let verifying = wanted & (usage::VERIFY_HASH | usage::VERIFY_MESSAGE) != 0;
    let same = algorithm == key.attributes.alg
        || (verifying && ecdsa.contains(&algorithm) && ecdsa.contains(&key.attributes.alg));
    if !same || key.attributes.usage & wanted == 0 {
        return Err(Status::NOT_PERMITTED);
    }
    Ok(())
}

fn public_of(key: &Key, out: &mut [u8; MAX_MATERIAL]) -> Result<usize, Status> {
    match key.attributes.key_type {
        key_type::ECC_KEY_PAIR_SECP_R1 => {
            let signer =
                p256::SigningKey::from_secret(key.material().try_into().unwrap()).map_err(|_| Status::DATA_CORRUPT)?;
            out.copy_from_slice(&signer.public_key());
            Ok(65)
        }
        key_type::ECC_KEY_PAIR_TWISTED_EDWARDS => {
            let signer = ed25519::SigningKey::from_seed(key.material().try_into().unwrap());
            out[..32].copy_from_slice(&signer.public_key());
            Ok(32)
        }
        key_type::ECC_PUBLIC_KEY_SECP_R1 | key_type::ECC_PUBLIC_KEY_TWISTED_EDWARDS => {
            out[..key.len].copy_from_slice(key.material());
            Ok(key.len)
        }
        _ => Err(Status::INVALID_ARGUMENT),
    }
}

enum Cipher {
    Aes128(Aes128Gcm),
    Aes256(Aes256Gcm),
    ChaCha(ChaCha20Poly1305),
}

impl Cipher {
    fn seal(&self, nonce: &[u8; NONCE_LEN], ad: &[u8], data: &mut [u8]) -> [u8; TAG_LEN] {
        match self {
            Self::Aes128(c) => c.seal(nonce, ad, data),
            Self::Aes256(c) => c.seal(nonce, ad, data),
            Self::ChaCha(c) => c.seal(nonce, ad, data),
        }
    }

    fn open(
        &self,
        nonce: &[u8; NONCE_LEN],
        ad: &[u8],
        data: &mut [u8],
        tag: &[u8; TAG_LEN],
    ) -> Result<(), hermes_crypto::aead::Unauthentic> {
        match self {
            Self::Aes128(c) => c.open(nonce, ad, data, tag),
            Self::Aes256(c) => c.open(nonce, ad, data, tag),
            Self::ChaCha(c) => c.open(nonce, ad, data, tag),
        }
    }
}

fn cipher(key: &Key) -> Result<Cipher, Status> {
    let material = key.material();
    Ok(match (key.attributes.key_type, material.len()) {
        (key_type::AES, 16) => Cipher::Aes128(Aes128Gcm::new(material.try_into().unwrap())),
        (key_type::AES, 32) => Cipher::Aes256(Aes256Gcm::new(material.try_into().unwrap())),
        (key_type::CHACHA20, 32) => Cipher::ChaCha(ChaCha20Poly1305::new(material.try_into().unwrap())),
        _ => return Err(Status::INVALID_ARGUMENT),
    })
}

/// PSA's `psa_hash_compute`, for the hashes there are.
pub fn hash_compute(algorithm: u32, input: &[u8], out: &mut [u8]) -> Result<usize, Status> {
    let mut digest = [0; 64];
    let len = match algorithm {
        alg::SHA_256 => {
            digest[..32].copy_from_slice(&hash::sha256(input));
            32
        }
        alg::SHA_384 => {
            digest[..48].copy_from_slice(&hash::sha384(input));
            48
        }
        alg::SHA_512 => {
            digest.copy_from_slice(&hash::sha512(input));
            64
        }
        _ => return Err(Status::NOT_SUPPORTED),
    };
    out.get_mut(..len)
        .ok_or(Status::BUFFER_TOO_SMALL)?
        .copy_from_slice(&digest[..len]);
    Ok(len)
}
