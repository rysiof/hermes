//! Encryption, as Zephyr's `crypto` class has it for ciphers: a session for an algorithm, a key and a direction,
//! and operations on whole messages. Nothing's done here but the rules about what's asked: the work's in
//! the device.

/// Why a crypto request failed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CryptoError {
    /// An algorithm it can't do.
    NotSupported,
    /// A key of a size that algorithm hasn't got.
    InvalidKey,
    /// An initialisation vector or message of the wrong size.
    InvalidLength,
    /// All its sessions are taken, or that one's gone.
    NoSession,
    /// More at once than it can handle.
    TooLong,
    Busy,
    /// The device said no, or it's stopped answering.
    Device,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Algorithm {
    AesEcb,
    AesCbc,
    AesCtr,
}

impl Algorithm {
    /// The size of its blocks, which a message must be a whole number of, if `whole_blocks` says so.
    pub const fn block_size(self) -> usize {
        16
    }

    pub const fn whole_blocks(self) -> bool {
        matches!(self, Algorithm::AesEcb | Algorithm::AesCbc)
    }

    /// The size of its initialisation vector.
    pub const fn iv_size(self) -> usize {
        match self {
            Algorithm::AesEcb => 0,
            Algorithm::AesCbc | Algorithm::AesCtr => 16,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Direction {
    Encrypt,
    Decrypt,
}

/// A key in use, until it's finished with.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Session {
    pub id: u64,
    pub algorithm: Algorithm,
    pub direction: Direction,
}

/// A device that can encrypt. A device of this class has `&'static dyn Crypto` as its `api`.
pub trait Crypto: Sync {
    fn begin_session(&self, algorithm: Algorithm, direction: Direction, key: &[u8]) -> Result<Session, CryptoError>;
    fn end_session(&self, session: Session) -> Result<(), CryptoError>;
    /// Writes the same length of `output` as it reads of `input`.
    fn run(&self, session: &Session, iv: &[u8], input: &[u8], output: &mut [u8]) -> Result<(), CryptoError>;
}

/// Whether a key is one of AES's three sizes.
pub const fn key_is_valid(key: &[u8]) -> bool {
    matches!(key.len(), 16 | 24 | 32)
}

/// Whether it's possible at all, before bothering a device with it.
pub fn check_operation(algorithm: Algorithm, iv: &[u8], input: &[u8], output: &[u8]) -> Result<(), CryptoError> {
    if iv.len() != algorithm.iv_size() {
        return Err(CryptoError::InvalidLength);
    }
    if input.len() != output.len() || input.is_empty() {
        return Err(CryptoError::InvalidLength);
    }
    if algorithm.whole_blocks() && !input.len().is_multiple_of(algorithm.block_size()) {
        return Err(CryptoError::InvalidLength);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_of_aes_sizes() {
        assert!(key_is_valid(&[0; 16]) && key_is_valid(&[0; 24]) && key_is_valid(&[0; 32]));
        assert!(!key_is_valid(&[0; 15]) && !key_is_valid(&[]));
    }

    #[test]
    fn an_operation_has_to_make_sense() {
        let block = [0; 16];
        let mut out = [0; 16];
        assert_eq!(check_operation(Algorithm::AesCbc, &block, &block, &out), Ok(()));
        assert_eq!(check_operation(Algorithm::AesEcb, &[], &block, &out), Ok(()));
        assert_eq!(
            check_operation(Algorithm::AesCbc, &[], &block, &out),
            Err(CryptoError::InvalidLength)
        );
        assert_eq!(
            check_operation(Algorithm::AesEcb, &block, &block, &out),
            Err(CryptoError::InvalidLength)
        );
        assert_eq!(
            check_operation(Algorithm::AesCbc, &block, &block[..8], &out[..8]),
            Err(CryptoError::InvalidLength)
        );
        assert_eq!(
            check_operation(Algorithm::AesCbc, &block, &block, &out[..8]),
            Err(CryptoError::InvalidLength)
        );
        assert_eq!(
            check_operation(Algorithm::AesCbc, &block, &[], &[]),
            Err(CryptoError::InvalidLength)
        );
        out[0] = 1;
        assert_eq!(
            check_operation(Algorithm::AesCtr, &block, &block[..8], &out[..8]),
            Ok(())
        );
    }
}
