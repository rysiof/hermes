//! The signature on a loadable module: Ed25519, over the module's ELF image, in a trailer after it.
//!
//! ```text
//! [ the ELF image, as the linker made it ] [ signature, 64 ] [ image length, 4, LE ] [ version, 4, LE ] [ "HERMESIG" ]
//! ```
//!
//! What's signed is `CONTEXT` and then SHA-512 of the image, so that a signature for a module can't be
//! passed off as one for anything else, and a module can't be cut short or added to. A loader that doesn't
//! check signatures doesn't see the trailer, as an ELF image is found from its headers, not its end.

use crate::ed25519::{self, SigningKey};
use crate::hash::Sha512;

pub const MAGIC: &[u8; 8] = b"HERMESIG";
pub const VERSION: u32 = 1;
pub const TRAILER: usize = 64 + 4 + 4 + 8;
/// What a signature's for, so that it's never valid for anything else signed with the same key.
pub const CONTEXT: &[u8; 32] = b"hermes loadable module, v1\0\0\0\0\0\0";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SignatureError {
    /// There's no trailer at all.
    Unsigned,
    /// There's a trailer, but not one that makes sense: a version this doesn't know, or the wrong length.
    Malformed,
    /// It's not the key's signature of this image.
    BadSignature,
}

fn message(image: &[u8]) -> [u8; 96] {
    let mut out = [0; 96];
    out[..32].copy_from_slice(CONTEXT);
    out[32..].copy_from_slice(&Sha512::digest(image));
    out
}

/// The image and its signature, if `signed` ends with a trailer.
pub fn split(signed: &[u8]) -> Result<(&[u8], [u8; 64]), SignatureError> {
    if signed.len() < TRAILER || &signed[signed.len() - 8..] != MAGIC {
        return Err(SignatureError::Unsigned);
    }
    let (image, trailer) = signed.split_at(signed.len() - TRAILER);
    let signature: [u8; 64] = trailer[..64].try_into().expect("64 bytes");
    let length = u32::from_le_bytes(trailer[64..68].try_into().expect("4 bytes"));
    let version = u32::from_le_bytes(trailer[68..72].try_into().expect("4 bytes"));
    if version != VERSION || length as usize != image.len() {
        return Err(SignatureError::Malformed);
    }
    Ok((image, signature))
}

/// The image, if `signed` is it with a valid signature by `public_key`.
pub fn verify<'a>(signed: &'a [u8], public_key: &[u8; 32]) -> Result<&'a [u8], SignatureError> {
    let (image, signature) = split(signed)?;
    ed25519::verify(public_key, &message(image), &signature).map_err(|_| SignatureError::BadSignature)?;
    Ok(image)
}

/// The trailer that signs `image` with `key`, to be written after it.
pub fn trailer(image: &[u8], key: &SigningKey) -> [u8; TRAILER] {
    let mut out = [0; TRAILER];
    out[..64].copy_from_slice(&key.sign(&message(image)));
    out[64..68].copy_from_slice(&(image.len() as u32).to_le_bytes());
    out[68..72].copy_from_slice(&VERSION.to_le_bytes());
    out[72..].copy_from_slice(MAGIC);
    out
}

/// A key written as 64 hex digits, at compile time, as Kconfig gives it. Anything else doesn't compile.
pub const fn public_key_from_hex(hex: &str) -> [u8; 32] {
    let bytes = hex.as_bytes();
    assert!(bytes.len() == 64, "a public key is 64 hex digits");
    let mut out = [0; 32];
    let mut i = 0;
    while i < 32 {
        out[i] = digit(bytes[2 * i]) << 4 | digit(bytes[2 * i + 1]);
        i += 1;
    }
    out
}

const fn digit(byte: u8) -> u8 {
    match byte {
        b'0'..=b'9' => byte - b'0',
        b'a'..=b'f' => byte - b'a' + 10,
        b'A'..=b'F' => byte - b'A' + 10,
        _ => panic!("a public key is hex digits"),
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::vec::Vec;

    fn signed(image: &[u8], key: &SigningKey) -> Vec<u8> {
        [image, &trailer(image, key)].concat()
    }

    #[test]
    fn a_signed_image_verifies_as_itself() {
        let key = SigningKey::from_seed(&[1; 32]);
        let image = b"\x7fELF and the rest of a module";
        let both = signed(image, &key);
        assert_eq!(verify(&both, &key.public_key()), Ok(&image[..]));
        assert_eq!(split(&both).map(|(image, _)| image), Ok(&image[..]));
    }

    #[test]
    fn every_byte_of_image_and_trailer_matters() {
        let key = SigningKey::from_seed(&[1; 32]);
        let image: Vec<u8> = (0..200).collect();
        let both = signed(&image, &key);
        for at in 0..both.len() {
            let mut changed = both.clone();
            changed[at] ^= 0x01;
            assert!(verify(&changed, &key.public_key()).is_err(), "byte {at}");
        }
    }

    #[test]
    fn nothing_else_is_taken_for_a_signature() {
        let key = SigningKey::from_seed(&[1; 32]);
        let other = SigningKey::from_seed(&[2; 32]);
        let image = [7; 100];
        assert_eq!(verify(&image, &key.public_key()), Err(SignatureError::Unsigned));
        assert_eq!(verify(&[], &key.public_key()), Err(SignatureError::Unsigned));
        assert_eq!(verify(MAGIC, &key.public_key()), Err(SignatureError::Unsigned));
        assert_eq!(
            verify(&signed(&image, &other), &key.public_key()),
            Err(SignatureError::BadSignature)
        );
        // Cut short, or added to, before the trailer.
        let both = signed(&image, &key);
        let short = [&image[..99], &both[100..]].concat();
        assert_eq!(verify(&short, &key.public_key()), Err(SignatureError::Malformed));
        let long = [&image[..], &[0], &both[100..]].concat();
        assert_eq!(verify(&long, &key.public_key()), Err(SignatureError::Malformed));
        // A trailer of another version.
        let mut later = both.clone();
        later[100 + 68] = 2;
        assert_eq!(verify(&later, &key.public_key()), Err(SignatureError::Malformed));
        // Signed twice is the first signature signing an image with a trailer, which isn't the same image.
        let twice = signed(&both, &key);
        assert_eq!(verify(&twice, &key.public_key()), Ok(&both[..]));
    }

    #[test]
    fn keys_come_from_hex() {
        let key = SigningKey::from_seed(&[1; 32]);
        let hex: std::string::String = key.public_key().iter().map(|b| std::format!("{b:02X}")).collect();
        assert_eq!(public_key_from_hex(&hex), key.public_key());
    }
}
