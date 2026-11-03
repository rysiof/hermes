//! Known answers, from the documents that define each primitive, for the host's tests and for images to
//! check themselves with: `vectors` is generated from those documents, and each function here says which
//! case went wrong, if one did. Nothing needs an allocator, and the largest buffer is a kilobyte.

pub mod vectors;

use crate::aead::{Aead, Aes128Gcm, Aes256Gcm, ChaCha20Poly1305};
use crate::drbg::HmacDrbg;
use crate::hash::{Sha256, Sha384, Sha512};
use crate::hmac::{HmacSha256, HmacSha384, HmacSha512};
use crate::{ed25519, hkdf, p256, x25519};

pub struct HmacCase {
    pub key: &'static [u8],
    pub data: &'static [u8],
    pub sha256: &'static [u8],
    pub sha384: &'static [u8],
    pub sha512: &'static [u8],
}

pub struct HkdfCase {
    pub ikm: &'static [u8],
    pub salt: &'static [u8],
    pub info: &'static [u8],
    pub prk: &'static [u8],
    pub okm: &'static [u8],
}

pub struct AeadCase {
    pub key: &'static [u8],
    pub nonce: &'static [u8],
    pub aad: &'static [u8],
    pub plaintext: &'static [u8],
    pub ciphertext: &'static [u8],
    pub tag: &'static [u8],
}

pub struct GcmCase {
    pub key: &'static [u8],
    pub nonce: &'static [u8],
    pub aad: &'static [u8],
    pub plaintext: &'static [u8],
    pub ciphertext: &'static [u8],
    pub tag: &'static [u8],
    /// Whether it's meant to open: NIST's decryption cases include some that mustn't.
    pub valid: bool,
}

pub struct X25519Case {
    pub scalar: &'static [u8],
    pub u: &'static [u8],
    pub out: &'static [u8],
}

pub struct Ed25519Case {
    pub secret: &'static [u8],
    pub public: &'static [u8],
    pub message: &'static [u8],
    pub signature: &'static [u8],
}

pub struct DrbgCase {
    pub entropy: &'static [u8],
    pub nonce: &'static [u8],
    pub personalization: &'static [u8],
    /// Entropy and additional input to reseed with, if the case reseeds.
    pub reseed: Option<(&'static [u8], &'static [u8])>,
    pub additional: [&'static [u8]; 2],
    pub returned: &'static [u8],
}

/// Which check failed.
pub type Failure = &'static str;

fn check(ok: bool, what: Failure) -> Result<(), Failure> {
    if ok { Ok(()) } else { Err(what) }
}

fn array<const N: usize>(bytes: &[u8]) -> [u8; N] {
    bytes.try_into().expect("vectors.rs has these at their sizes")
}

/// FIPS 180-4's SHA-2, by NIST's short messages, and the same again a byte at a time.
pub fn sha2() -> Result<(), Failure> {
    for (message, digest) in &vectors::SHA256 {
        check(Sha256::digest(message) == *digest, "SHA-256")?;
        let mut hash = Sha256::new();
        message.iter().for_each(|byte| hash.update(&[*byte]));
        check(hash.finish() == *digest, "SHA-256 a byte at a time")?;
    }
    for (message, digest) in &vectors::SHA384 {
        check(Sha384::digest(message) == *digest, "SHA-384")?;
    }
    for (message, digest) in &vectors::SHA512 {
        check(Sha512::digest(message) == *digest, "SHA-512")?;
    }
    Ok(())
}

/// RFC 4231's HMACs, with case 5 compared only as far as it goes.
pub fn hmac() -> Result<(), Failure> {
    for case in &vectors::RFC4231 {
        let n = case.sha256.len();
        check(
            HmacSha256::mac(case.key, case.data)[..n] == *case.sha256,
            "HMAC-SHA-256",
        )?;
        let n = case.sha384.len();
        check(
            HmacSha384::mac(case.key, case.data)[..n] == *case.sha384,
            "HMAC-SHA-384",
        )?;
        let n = case.sha512.len();
        check(
            HmacSha512::mac(case.key, case.data)[..n] == *case.sha512,
            "HMAC-SHA-512",
        )?;
        let mut mac = HmacSha256::new(case.key);
        mac.update(case.data);
        check(mac.verify(case.sha256).is_ok(), "HMAC-SHA-256 verify")?;
    }
    Ok(())
}

/// RFC 5869's HKDF with SHA-256.
pub fn hkdf() -> Result<(), Failure> {
    for case in &vectors::RFC5869 {
        let prk = hkdf::extract_sha256(case.salt, case.ikm);
        check(prk == case.prk, "HKDF-Extract")?;
        let mut okm = [0; 82];
        let okm = &mut okm[..case.okm.len()];
        hkdf::expand_sha256(&prk, &[case.info], okm).map_err(|_| "HKDF-Expand length")?;
        check(okm == case.okm, "HKDF-Expand")?;
    }
    Ok(())
}

fn aead_case(
    aead: &dyn Aead,
    nonce: &[u8],
    aad: &[u8],
    plaintext: &[u8],
    ciphertext: &[u8],
    tag: &[u8],
) -> Result<(), Failure> {
    let mut buffer = [0; 512];
    let data = &mut buffer[..plaintext.len()];
    data.copy_from_slice(plaintext);
    let sealed = aead.seal(&array(nonce), aad, data);
    check(data == ciphertext && sealed == tag, "AEAD seal")?;
    check(aead.open(&array(nonce), aad, data, &array(tag)).is_ok(), "AEAD open")?;
    check(data == plaintext, "AEAD opened")?;
    data.copy_from_slice(ciphertext);
    let mut wrong = array::<16>(tag);
    wrong[0] ^= 0x80;
    check(
        aead.open(&array(nonce), aad, data, &wrong).is_err(),
        "AEAD took a wrong tag",
    )?;
    check(data.iter().all(|byte| *byte == 0), "AEAD left an unauthentic message")
}

/// RFC 8439's ChaCha20-Poly1305, and AES-GCM from NIST's GCMVS, including one that has to fail.
pub fn aead() -> Result<(), Failure> {
    for case in &vectors::RFC8439 {
        let aead = ChaCha20Poly1305::new(&array(case.key));
        aead_case(&aead, case.nonce, case.aad, case.plaintext, case.ciphertext, case.tag)?;
    }
    for case in &vectors::GCM {
        let aead: &dyn Aead = match case.key.len() {
            16 => &Aes128Gcm::new(&array(case.key)),
            _ => &Aes256Gcm::new(&array(case.key)),
        };
        if case.valid {
            aead_case(aead, case.nonce, case.aad, case.plaintext, case.ciphertext, case.tag)?;
        } else {
            let mut data = [0; 64];
            let data = &mut data[..case.ciphertext.len()];
            data.copy_from_slice(case.ciphertext);
            check(
                aead.open(&array(case.nonce), case.aad, data, &array(case.tag)).is_err(),
                "AES-GCM opened what NIST says it mustn't",
            )?;
        }
    }
    Ok(())
}

/// RFC 7748's X25519, and its Diffie-Hellman example.
pub fn x25519() -> Result<(), Failure> {
    for case in &vectors::RFC7748 {
        check(x25519::x25519(array(case.scalar), array(case.u)) == case.out, "X25519")?;
    }
    let [alice, alice_public, bob, bob_public, shared] = vectors::RFC7748_DH;
    let alice = x25519::SecretKey::from_bytes(array(alice));
    let bob = x25519::SecretKey::from_bytes(array(bob));
    check(
        alice.public_key() == alice_public && bob.public_key() == bob_public,
        "X25519 public keys",
    )?;
    check(
        alice.diffie_hellman(&array(bob_public)) == Ok(array(shared)),
        "X25519 Alice",
    )?;
    check(
        bob.diffie_hellman(&array(alice_public)) == Ok(array(shared)),
        "X25519 Bob",
    )?;
    x25519_iterated(1)
}

/// RFC 7748 §5.2's iterations: k and u both start at 9, then k becomes the result and u the old k. There
/// are answers for 1 and 1000.
pub fn x25519_iterated(times: usize) -> Result<(), Failure> {
    let expected = match times {
        1 => vectors::RFC7748_ITERATED[0],
        1000 => vectors::RFC7748_ITERATED[1],
        _ => return Err("RFC 7748 has no answer for that many"),
    };
    let (mut k, mut u) = (x25519::BASEPOINT, x25519::BASEPOINT);
    for _ in 0..times {
        let next = x25519::x25519(k, u);
        u = k;
        k = next;
    }
    check(k == expected, "X25519 iterated")
}

/// RFC 8032's Ed25519: the public key from the secret, the signature, and that it verifies.
pub fn ed25519() -> Result<(), Failure> {
    for case in &vectors::RFC8032 {
        let key = ed25519::SigningKey::from_seed(&array(case.secret));
        check(key.public_key() == case.public, "Ed25519 public key")?;
        let signature = key.sign(case.message);
        check(signature == case.signature, "Ed25519 signature")?;
        check(
            ed25519::verify(&array(case.public), case.message, &signature).is_ok(),
            "Ed25519 verify",
        )?;
        let mut wrong = signature;
        wrong[63] ^= 0x01;
        check(
            ed25519::verify(&array(case.public), case.message, &wrong).is_err(),
            "Ed25519 took a wrong one",
        )?;
    }
    Ok(())
}

/// RFC 6979's P-256 signatures with SHA-256, which have to verify, and not for each other's messages.
pub fn p256() -> Result<(), Failure> {
    let public = vectors::RFC6979_P256_PUBLIC;
    for (message, signature) in &vectors::RFC6979_P256 {
        check(
            p256::verify_sha256(public, message, signature, p256::Encoding::Fixed).is_ok(),
            "P-256 verify",
        )?;
    }
    let [(sample, _), (_, test)] = vectors::RFC6979_P256;
    check(
        p256::verify_sha256(public, sample, test, p256::Encoding::Fixed).is_err(),
        "P-256 took another message's",
    )
}

/// HMAC-DRBG from NIST's DRBGVS: instantiate, reseed if the case does, generate twice, and the second is
/// what it says.
pub fn drbg() -> Result<(), Failure> {
    for case in &vectors::HMAC_DRBG {
        let mut drbg = HmacDrbg::new(case.entropy, case.nonce, case.personalization, 10).map_err(|_| "DRBG new")?;
        if let Some((entropy, additional)) = case.reseed {
            drbg.reseed(entropy, additional).map_err(|_| "DRBG reseed")?;
        }
        let mut out = [0; 128];
        drbg.generate(&mut out, case.additional[0])
            .map_err(|_| "DRBG generate")?;
        drbg.generate(&mut out, case.additional[1])
            .map_err(|_| "DRBG generate")?;
        check(out == case.returned, "HMAC-DRBG")?;
    }
    Ok(())
}

/// All of them, as an image would check itself: everything but the thousand iterations of X25519.
pub fn all() -> Result<(), Failure> {
    sha2()?;
    hmac()?;
    hkdf()?;
    aead()?;
    x25519()?;
    ed25519()?;
    p256()?;
    drbg()
}
