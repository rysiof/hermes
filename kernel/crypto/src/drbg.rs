//! HMAC-DRBG with SHA-256, from NIST SP 800-90A Rev. 1 §10.1.2: a generator that's as unpredictable as
//! what seeds it, and stays so after its state is seen, as each request ends by moving the key on.
//!
//! It has no entropy of its own: `hermes::crypto::rng` gives it some, and decides when to reseed. Here are
//! only its rules, among them that after `reseed_interval` requests it refuses until it's reseeded.

use crate::hmac::HmacSha256;
use zeroize::Zeroize;

/// SP 800-90A's limit on one request, of 2^19 bits.
pub const MAX_REQUEST: usize = 1 << 16;
/// Its limit on requests between reseeds, which is 2^48.
pub const MAX_RESEED_INTERVAL: u64 = 1 << 48;
/// At least the security strength, 256 bits for SHA-256, of entropy.
pub const MIN_ENTROPY: usize = 32;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DrbgError {
    /// It's made as many requests as it's allowed since it was last seeded.
    ReseedRequired,
    /// More than `MAX_REQUEST` at once.
    TooLong,
    /// Fewer than `MIN_ENTROPY` bytes of entropy to seed it with.
    NotEnoughEntropy,
}

/// The state, wiped when it's dropped.
pub struct HmacDrbg {
    key: [u8; 32],
    value: [u8; 32],
    counter: u64,
    reseed_interval: u64,
}

impl HmacDrbg {
    /// Instantiates it from `entropy`, a `nonce` and a `personalization` string, which may be empty. The
    /// nonce needn't be secret, but shouldn't repeat: SP 800-90A allows taking it from the entropy too.
    pub fn new(entropy: &[u8], nonce: &[u8], personalization: &[u8], reseed_interval: u64) -> Result<Self, DrbgError> {
        if entropy.len() < MIN_ENTROPY {
            return Err(DrbgError::NotEnoughEntropy);
        }
        let mut drbg = Self {
            key: [0; 32],
            value: [1; 32],
            counter: 1,
            reseed_interval: reseed_interval.clamp(1, MAX_RESEED_INTERVAL),
        };
        drbg.update(&[entropy, nonce, personalization]);
        Ok(drbg)
    }

    /// HMAC_DRBG_Update: the key and value moved on by `data`, which is all its pieces one after another.
    fn update(&mut self, data: &[&[u8]]) {
        for round in [0u8, 1] {
            let mut mac = HmacSha256::new(&self.key);
            mac.update(&self.value);
            mac.update(&[round]);
            for piece in data {
                mac.update(piece);
            }
            self.key = mac.finish();
            self.value = HmacSha256::mac(&self.key, &self.value);
            if data.iter().all(|piece| piece.is_empty()) {
                break;
            }
        }
    }

    /// Mixes in fresh `entropy`, and `additional` input if there's any, and starts counting again.
    pub fn reseed(&mut self, entropy: &[u8], additional: &[u8]) -> Result<(), DrbgError> {
        if entropy.len() < MIN_ENTROPY {
            return Err(DrbgError::NotEnoughEntropy);
        }
        self.update(&[entropy, additional]);
        self.counter = 1;
        Ok(())
    }

    /// Whether the next request would be refused.
    pub fn needs_reseed(&self) -> bool {
        self.counter > self.reseed_interval
    }

    /// Fills `out`, with `additional` input mixed in first if there's any.
    pub fn generate(&mut self, out: &mut [u8], additional: &[u8]) -> Result<(), DrbgError> {
        if out.len() > MAX_REQUEST {
            return Err(DrbgError::TooLong);
        }
        if self.needs_reseed() {
            return Err(DrbgError::ReseedRequired);
        }
        if !additional.is_empty() {
            self.update(&[additional]);
        }
        for chunk in out.chunks_mut(32) {
            self.value = HmacSha256::mac(&self.key, &self.value);
            chunk.copy_from_slice(&self.value[..chunk.len()]);
        }
        self.update(&[additional]);
        self.counter += 1;
        Ok(())
    }
}

impl Drop for HmacDrbg {
    fn drop(&mut self) {
        self.key.zeroize();
        self.value.zeroize();
    }
}

impl core::fmt::Debug for HmacDrbg {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("HmacDrbg")
            .field("counter", &self.counter)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Rsp;

    #[test]
    fn nist_examples() {
        crate::kat::drbg().unwrap();
    }

    /// Every SHA-256 case NIST's DRBGVS files have, as trim.py kept them: instantiate, reseed if there's a
    /// reseed, generate twice, and the second is the answer.
    #[test]
    fn nist_cases() {
        let mut count = 0;
        for file in ["HMAC_DRBG_reseed.rsp", "HMAC_DRBG_no_reseed.rsp"] {
            for case in Rsp::load(file).cases() {
                let mut drbg = HmacDrbg::new(
                    &case.bytes("EntropyInput"),
                    &case.bytes("Nonce"),
                    &case.bytes("PersonalizationString"),
                    10,
                )
                .unwrap();
                if case.has("EntropyInputReseed") {
                    drbg.reseed(&case.bytes("EntropyInputReseed"), &case.bytes("AdditionalInputReseed"))
                        .unwrap();
                }
                let additional = case.all_bytes("AdditionalInput");
                let mut out = std::vec![0; case.bytes("ReturnedBits").len()];
                drbg.generate(&mut out, &additional[0]).unwrap();
                drbg.generate(&mut out, &additional[1]).unwrap();
                assert_eq!(out, case.bytes("ReturnedBits"), "{file} {}", case.get("COUNT"));
                count += 1;
            }
        }
        assert!(count >= 100, "only {count}");
    }
    extern crate std;

    #[test]
    fn it_refuses_once_its_interval_is_up_until_reseeded() {
        let mut drbg = HmacDrbg::new(&[1; 32], b"nonce", b"", 3).unwrap();
        let mut out = [0; 16];
        for _ in 0..3 {
            drbg.generate(&mut out, b"").unwrap();
        }
        assert!(drbg.needs_reseed());
        assert_eq!(drbg.generate(&mut out, b""), Err(DrbgError::ReseedRequired));
        assert_eq!(drbg.reseed(&[2; 31], b""), Err(DrbgError::NotEnoughEntropy));
        drbg.reseed(&[2; 32], b"").unwrap();
        drbg.generate(&mut out, b"").unwrap();
    }

    #[test]
    fn too_little_entropy_or_too_much_asked_is_refused() {
        assert_eq!(
            HmacDrbg::new(&[1; 31], b"", b"", 10).err(),
            Some(DrbgError::NotEnoughEntropy)
        );
        let mut drbg = HmacDrbg::new(&[1; 32], b"", b"", 10).unwrap();
        let mut out = std::vec![0; MAX_REQUEST + 1];
        assert_eq!(drbg.generate(&mut out, b""), Err(DrbgError::TooLong));
        drbg.generate(&mut out[..MAX_REQUEST], b"").unwrap();
    }

    /// The same seed gives the same bytes, and a request's bytes aren't the next one's.
    #[test]
    fn requests_follow_from_the_seed_alone() {
        let mut a = HmacDrbg::new(&[9; 32], b"n", b"p", 100).unwrap();
        let mut b = HmacDrbg::new(&[9; 32], b"n", b"p", 100).unwrap();
        let (mut x, mut y) = ([0; 70], [0; 70]);
        a.generate(&mut x, b"").unwrap();
        b.generate(&mut y, b"").unwrap();
        assert_eq!(x, y);
        let first = x;
        a.generate(&mut x, b"").unwrap();
        assert_ne!(x, first);
        b.generate(&mut y, b"extra").unwrap();
        assert_ne!(x, y);
    }
}
