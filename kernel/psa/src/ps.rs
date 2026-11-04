//! Protected Storage: items kept on a medium anyone may read and write, as external flash would
//! be, so that only cryptography protects them.
//!
//! Each item is a slot on the medium, sealed with AES-256-GCM under a key derived inside Secure
//! state from the hardware unique key, with a fresh random nonce each time it's written. What
//! the slot's header says, its UID, flags, length and counter, is the additional data, so none of
//! it can be changed either. The counter is the store's generation when the item was written,
//! which only goes up, and Internal Trusted Storage, which nobody outside Secure state can reach,
//! keeps the counter each item has to have. A slot that doesn't authenticate is refused with
//! `INVALID_SIGNATURE`; one that does but is older than ITS says, put back from a copy, with
//! `DATA_CORRUPT`.

use crate::abi::{Status, StorageInfo, storage_flags};
use crate::its::{Its, OWNER_PS};
use hermes_crypto::aead::{Aead, Aes256Gcm, NONCE_LEN, TAG_LEN};
use hermes_crypto::drbg::HmacDrbg;
use hermes_crypto::hkdf;
use zeroize::Zeroize;

/// What Protected Storage is kept on: bytes that may change under it at any time.
pub trait Medium {
    fn size(&self) -> usize;
    fn read(&self, offset: usize, out: &mut [u8]);
    fn write(&mut self, offset: usize, data: &[u8]);
}

/// The most one item holds.
pub const MAX_DATA: usize = 512;
/// A slot: the header, the nonce, the tag, then the sealed data.
pub const SLOT: usize = 576;
pub const MAX_SLOTS: usize = 32;

/// The slot's layout, which anyone reaching the medium can see anyway: its magic number, flags,
/// UID, length and counter, little-endian, then the nonce, the tag and the sealed data.
pub const MAGIC: u32 = 0x3153_5048; // "HPS1"
pub const HEADER: usize = 24;
pub const UID_AT: usize = 8;
pub const NONCE_AT: usize = HEADER;
pub const TAG_AT: usize = NONCE_AT + NONCE_LEN;
pub const DATA_AT: usize = TAG_AT + TAG_LEN;
const _: () = assert!(DATA_AT + MAX_DATA <= SLOT);

/// The generation, in ITS under `OWNER_PS` at UID 0.
const GENERATION_UID: u64 = 0;

/// What ITS keeps for each item: the counter its slot has to have, and its flags.
fn record(its: &Its, uid: u64) -> Result<Option<(u32, u32)>, Status> {
    let mut bytes = [0; 8];
    match its.get(OWNER_PS, uid, 0, &mut bytes) {
        Ok(8) => Ok(Some((crate::abi::word(&bytes[0..4]), crate::abi::word(&bytes[4..8])))),
        Ok(_) => Err(Status::DATA_CORRUPT),
        Err(Status::DOES_NOT_EXIST) => Ok(None),
        Err(e) => Err(e),
    }
}

struct Header {
    flags: u32,
    uid: u64,
    len: u32,
    counter: u32,
}

impl Header {
    fn to_bytes(&self) -> [u8; HEADER] {
        let mut out = [0; HEADER];
        out[0..4].copy_from_slice(&MAGIC.to_le_bytes());
        out[4..8].copy_from_slice(&self.flags.to_le_bytes());
        out[8..16].copy_from_slice(&self.uid.to_le_bytes());
        out[16..20].copy_from_slice(&self.len.to_le_bytes());
        out[20..24].copy_from_slice(&self.counter.to_le_bytes());
        out
    }

    fn from_bytes(bytes: &[u8]) -> Option<Self> {
        (crate::abi::word(&bytes[0..4]) == MAGIC).then(|| Self {
            flags: crate::abi::word(&bytes[4..8]),
            uid: u64::from_le_bytes(bytes[8..16].try_into().unwrap()),
            len: crate::abi::word(&bytes[16..20]),
            counter: crate::abi::word(&bytes[20..24]),
        })
    }
}

pub struct Ps<M: Medium> {
    medium: M,
    cipher: Aes256Gcm,
    slots: usize,
}

impl<M: Medium> Ps<M> {
    /// Protected Storage on `medium`, sealed with a key from `huk`.
    pub fn new(medium: M, huk: &[u8; 32]) -> Self {
        let prk = hkdf::extract_sha256(b"hermes psa", huk);
        let mut key = [0; 32];
        hkdf::expand_sha256(&prk, &[b"protected storage aes-256-gcm v1"], &mut key).expect("32 bytes is short");
        let cipher = Aes256Gcm::new(&key);
        key.zeroize();
        let slots = (medium.size() / SLOT).min(MAX_SLOTS);
        Self { medium, cipher, slots }
    }

    /// Where the slot for `uid` is, by what the medium says, which only finds it: nothing in it is
    /// believed until it authenticates.
    fn find(&self, uid: u64) -> Option<usize> {
        (0..self.slots).find(|&slot| {
            let mut header = [0; HEADER];
            self.medium.read(slot * SLOT, &mut header);
            Header::from_bytes(&header).is_some_and(|h| h.uid == uid)
        })
    }

    fn free(&self) -> Option<usize> {
        (0..self.slots).find(|&slot| {
            let mut header = [0; HEADER];
            self.medium.read(slot * SLOT, &mut header);
            Header::from_bytes(&header).is_none()
        })
    }

    pub fn set(&mut self, its: &mut Its, rng: &mut HmacDrbg, uid: u64, flags: u32, data: &[u8]) -> Result<(), Status> {
        if uid == 0 {
            return Err(Status::INVALID_ARGUMENT);
        }
        if flags & !storage_flags::ALL != 0 {
            return Err(Status::NOT_SUPPORTED);
        }
        if data.len() > MAX_DATA {
            return Err(Status::INSUFFICIENT_STORAGE);
        }
        if let Some((_, existing)) = record(its, uid)?
            && existing & storage_flags::WRITE_ONCE != 0
        {
            return Err(Status::NOT_PERMITTED);
        }
        let slot = self
            .find(uid)
            .or_else(|| self.free())
            .ok_or(Status::INSUFFICIENT_STORAGE)?;
        let generation = record(its, GENERATION_UID)?.map_or(0, |(g, _)| g);
        let counter = generation.checked_add(1).ok_or(Status::INSUFFICIENT_STORAGE)?;
        let header = Header {
            flags,
            uid,
            len: data.len() as u32,
            counter,
        }
        .to_bytes();
        let mut nonce = [0; NONCE_LEN];
        rng.generate(&mut nonce, b"ps nonce")
            .map_err(|_| Status::INSUFFICIENT_ENTROPY)?;
        let mut sealed = [0; MAX_DATA];
        sealed[..data.len()].copy_from_slice(data);
        let tag = self.cipher.seal(&nonce, &header, &mut sealed[..data.len()]);
        // The counters first: if the slot then isn't written, the item is refused as old, rather
        // than an old copy of it being believed.
        let mut bytes = [0; 8];
        bytes[0..4].copy_from_slice(&counter.to_le_bytes());
        its.set(OWNER_PS, GENERATION_UID, 0, &bytes)?;
        bytes[4..8].copy_from_slice(&flags.to_le_bytes());
        its.set(OWNER_PS, uid, 0, &bytes)?;
        let at = slot * SLOT;
        self.medium.write(at + DATA_AT, &sealed[..data.len()]);
        self.medium.write(at + NONCE_AT, &nonce);
        self.medium.write(at + TAG_AT, &tag);
        self.medium.write(at, &header);
        Ok(())
    }

    /// The item's plaintext, all of it, into `out`, which holds `MAX_DATA`: answers its length and
    /// its flags.
    fn open(&self, its: &Its, uid: u64, out: &mut [u8; MAX_DATA]) -> Result<(usize, u32), Status> {
        if uid == 0 {
            return Err(Status::INVALID_ARGUMENT);
        }
        let (counter, flags) = record(its, uid)?.ok_or(Status::DOES_NOT_EXIST)?;
        // ITS says it's there, so a slot that can't be found has been tampered with.
        let slot = self.find(uid).ok_or(Status::DATA_CORRUPT)?;
        let at = slot * SLOT;
        let mut header = [0; HEADER];
        let mut nonce = [0; NONCE_LEN];
        let mut tag = [0; TAG_LEN];
        self.medium.read(at, &mut header);
        self.medium.read(at + NONCE_AT, &mut nonce);
        self.medium.read(at + TAG_AT, &mut tag);
        let found = Header::from_bytes(&header).ok_or(Status::DATA_CORRUPT)?;
        let len = found.len as usize;
        if len > MAX_DATA {
            return Err(Status::INVALID_SIGNATURE);
        }
        self.medium.read(at + DATA_AT, &mut out[..len]);
        self.cipher
            .open(&nonce, &header, &mut out[..len], &tag)
            .map_err(|_| Status::INVALID_SIGNATURE)?;
        if found.counter != counter || found.flags != flags {
            out.zeroize();
            return Err(Status::DATA_CORRUPT);
        }
        Ok((len, flags))
    }

    pub fn get(&self, its: &Its, uid: u64, offset: usize, out: &mut [u8]) -> Result<usize, Status> {
        let mut plain = [0; MAX_DATA];
        let result = self.open(its, uid, &mut plain).and_then(|(len, _)| {
            if offset > len {
                return Err(Status::INVALID_ARGUMENT);
            }
            let n = out.len().min(len - offset);
            out[..n].copy_from_slice(&plain[offset..offset + n]);
            Ok(n)
        });
        plain.zeroize();
        result
    }

    pub fn info(&self, its: &Its, uid: u64) -> Result<StorageInfo, Status> {
        let mut plain = [0; MAX_DATA];
        let result = self.open(its, uid, &mut plain).map(|(len, flags)| StorageInfo {
            capacity: len as u32,
            size: len as u32,
            flags,
        });
        plain.zeroize();
        result
    }

    pub fn remove(&mut self, its: &mut Its, uid: u64) -> Result<(), Status> {
        if uid == 0 {
            return Err(Status::INVALID_ARGUMENT);
        }
        let (_, flags) = record(its, uid)?.ok_or(Status::DOES_NOT_EXIST)?;
        if flags & storage_flags::WRITE_ONCE != 0 {
            return Err(Status::NOT_PERMITTED);
        }
        its.remove(OWNER_PS, uid)?;
        if let Some(slot) = self.find(uid) {
            self.medium.write(slot * SLOT, &[0; HEADER]);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use crate::its::Image;
    use std::boxed::Box;
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::vec::Vec;

    /// A medium the test can reach behind the store's back, as an attacker would.
    #[derive(Clone)]
    struct Ram(Rc<RefCell<Vec<u8>>>);

    impl Medium for Ram {
        fn size(&self) -> usize {
            self.0.borrow().len()
        }
        fn read(&self, offset: usize, out: &mut [u8]) {
            out.copy_from_slice(&self.0.borrow()[offset..offset + out.len()]);
        }
        fn write(&mut self, offset: usize, data: &[u8]) {
            self.0.borrow_mut()[offset..offset + data.len()].copy_from_slice(data);
        }
    }

    fn setup() -> (Its<'static>, HmacDrbg, Ram, Ps<Ram>) {
        let (its, _) = Its::open(Box::leak(Box::new(Image::zeroed())), &[3; 32]);
        let rng = HmacDrbg::new(&[1; 32], &[2; 16], b"test", 1000).unwrap();
        let ram = Ram(Rc::new(RefCell::new(std::vec![0; 0x10000])));
        let ps = Ps::new(ram.clone(), &[3; 32]);
        (its, rng, ram, ps)
    }

    #[test]
    fn items_round_trip_and_are_not_in_the_clear() {
        let (mut its, mut rng, ram, mut ps) = setup();
        ps.set(&mut its, &mut rng, 1, 0, b"a secret worth keeping").unwrap();
        let mut out = [0; 64];
        assert_eq!(ps.get(&its, 1, 0, &mut out), Ok(22));
        assert_eq!(&out[..22], b"a secret worth keeping");
        assert_eq!(ps.info(&its, 1).unwrap().size, 22);
        assert!(!ram.0.borrow().windows(8).any(|w| w == b"a secret"));
        assert_eq!(ps.get(&its, 2, 0, &mut out), Err(Status::DOES_NOT_EXIST));
    }

    #[test]
    fn any_byte_changed_is_refused() {
        let (mut its, mut rng, ram, mut ps) = setup();
        ps.set(&mut its, &mut rng, 1, 0, b"data").unwrap();
        for at in 0..DATA_AT + 4 {
            ram.0.borrow_mut()[at] ^= 0x10;
            let mut out = [0; 8];
            let result = ps.get(&its, 1, 0, &mut out);
            assert!(
                matches!(result, Err(Status::INVALID_SIGNATURE | Status::DATA_CORRUPT)),
                "byte {at}: {result:?}"
            );
            ram.0.borrow_mut()[at] ^= 0x10;
        }
        let mut out = [0; 8];
        assert_eq!(ps.get(&its, 1, 0, &mut out), Ok(4));
    }

    #[test]
    fn an_old_copy_put_back_is_refused() {
        let (mut its, mut rng, ram, mut ps) = setup();
        ps.set(&mut its, &mut rng, 1, 0, b"old").unwrap();
        let old: Vec<u8> = ram.0.borrow()[..SLOT].to_vec();
        ps.set(&mut its, &mut rng, 1, 0, b"new").unwrap();
        ram.0.borrow_mut()[..SLOT].copy_from_slice(&old);
        let mut out = [0; 8];
        assert_eq!(ps.get(&its, 1, 0, &mut out), Err(Status::DATA_CORRUPT));
        // Nor after it's removed, or removed and written again.
        ps.remove(&mut its, 1).unwrap();
        ram.0.borrow_mut()[..SLOT].copy_from_slice(&old);
        assert_eq!(ps.get(&its, 1, 0, &mut out), Err(Status::DOES_NOT_EXIST));
        ps.set(&mut its, &mut rng, 1, 0, b"again").unwrap();
        ram.0.borrow_mut()[..SLOT].copy_from_slice(&old);
        assert_eq!(ps.get(&its, 1, 0, &mut out), Err(Status::DATA_CORRUPT));
    }

    #[test]
    fn another_key_reads_nothing() {
        let (mut its, mut rng, ram, mut ps) = setup();
        ps.set(&mut its, &mut rng, 1, 0, b"data").unwrap();
        let other = Ps::new(ram, &[4; 32]);
        let mut out = [0; 8];
        assert_eq!(other.get(&its, 1, 0, &mut out), Err(Status::INVALID_SIGNATURE));
    }
}
