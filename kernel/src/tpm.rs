//! TPMs: a TPM 2.0 found by its devicetree label, for random bytes, and for measuring: extending a PCR with
//! the hash of something before it's trusted, so that what the PCR holds says what ran. Zephyr has no TPM
//! support; this is from the TCG's specifications, and held against swtpm.
//!
//! ```ignore
//! let tpm = hermes::tpm::get("tpm0")?;
//! hermes::tpm::measure(tpm, 10, image)?;
//! let pcr = tpm.pcr_read(10)?;
//! ```
//!
//! A PCR can't be set, only extended, and the SHA-256 bank is the one used. PCRs 0 to 15 keep what they hold
//! until the TPM's restarted, 16 and 23 can be reset by anyone, and 17 to 22 belong to localities this
//! doesn't use.

pub use hermes_drivers::tpm::{Identity, PCRS, SHA256_SIZE, Tpm, TpmError, TpmRef};

/// The TPM labelled this in the devicetree, if it's started.
pub fn get(name: &str) -> Option<TpmRef> {
    let device = crate::device::get(name)?;
    device.is_ready().then(|| hermes_drivers::tpm::of(device))?
}

/// Extends a PCR with the SHA-256 of `data`, and returns that digest, which is what a log of measurements
/// keeps.
pub fn measure(tpm: TpmRef, pcr: u32, data: &[u8]) -> Result<[u8; SHA256_SIZE], TpmError> {
    let digest = hermes_crypto::hash::sha256(data);
    tpm.pcr_extend(pcr, &digest)?;
    Ok(digest)
}

/// What a PCR that held `start` holds after these digests are extended into it, in order: what a verifier
/// works out from a log, to hold against the PCR.
pub fn replay(start: [u8; SHA256_SIZE], digests: &[[u8; SHA256_SIZE]]) -> [u8; SHA256_SIZE] {
    hermes_kcore::tpm::extended(start, digests, |one, two| {
        let mut both = [0; 2 * SHA256_SIZE];
        both[..SHA256_SIZE].copy_from_slice(&one[..SHA256_SIZE]);
        both[SHA256_SIZE..].copy_from_slice(&two[..SHA256_SIZE]);
        hermes_crypto::hash::sha256(&both)
    })
}
