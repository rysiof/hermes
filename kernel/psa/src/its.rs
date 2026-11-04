//! Internal Trusted Storage: items in memory only Secure state can reach, kept as they are, with
//! nothing to hide them from anyone who can reach that memory, as nobody else can.
//!
//! The store is one [`Image`], which the Secure image places in its own RAM at an address its
//! linker script reserves and its startup never clears, so it outlives a reset. Its digest says
//! whether what's there is a store at all, as after power-on it's whatever RAM held: if it isn't,
//! the store starts empty, with a new hardware unique key. Items belong to an owner: the
//! Non-secure client, or the services themselves for persistent keys and Protected Storage's
//! counters, and one owner can't name another's.

use crate::abi::{Status, StorageInfo, storage_flags};
use hermes_crypto::hash::Sha256;
use zeroize::Zeroize;

pub const ENTRIES: usize = 48;
/// The most one item holds.
pub const MAX_DATA: usize = 512;

const MAGIC: u32 = 0x5354_4948; // "HITS"
const VERSION: u32 = 1;

/// The Non-secure client's items.
pub const OWNER_NONSECURE: i32 = crate::abi::NONSECURE_CLIENT_ID;
/// Persistent keys, by their ID.
pub const OWNER_KEYS: i32 = 1;
/// Protected Storage's counters, by the item's UID, and its generation, at UID 0.
pub const OWNER_PS: i32 = 2;

#[derive(Clone, Copy)]
#[repr(C)]
pub struct Entry {
    used: u32,
    owner: i32,
    uid: u64,
    flags: u32,
    len: u32,
    data: [u8; MAX_DATA],
}

/// The whole store, as it lies in memory: any bytes at all are a value of it.
#[repr(C)]
pub struct Image {
    magic: u32,
    version: u32,
    digest: [u8; 32],
    huk: [u8; 32],
    boots: u32,
    _reserved: u32,
    entries: [Entry; ENTRIES],
}

impl Image {
    pub const fn zeroed() -> Self {
        const EMPTY: Entry = Entry {
            used: 0,
            owner: 0,
            uid: 0,
            flags: 0,
            len: 0,
            data: [0; MAX_DATA],
        };
        Self {
            magic: 0,
            version: 0,
            digest: [0; 32],
            huk: [0; 32],
            boots: 0,
            _reserved: 0,
            entries: [EMPTY; ENTRIES],
        }
    }

    fn compute_digest(&self) -> [u8; 32] {
        let mut hash = Sha256::new();
        hash.update(&self.magic.to_le_bytes());
        hash.update(&self.version.to_le_bytes());
        hash.update(&self.huk);
        hash.update(&self.boots.to_le_bytes());
        for entry in &self.entries {
            hash.update(&entry.used.to_le_bytes());
            hash.update(&entry.owner.to_le_bytes());
            hash.update(&entry.uid.to_le_bytes());
            hash.update(&entry.flags.to_le_bytes());
            hash.update(&entry.len.to_le_bytes());
            hash.update(&entry.data);
        }
        hash.finish()
    }
}

/// Where entry `index`'s data is in an [`Image`]: for a test that has the Secure image's checks
/// look at a word of ITS whose value it chose.
pub const fn data_offset(index: usize) -> usize {
    core::mem::offset_of!(Image, entries) + index * size_of::<Entry>() + core::mem::offset_of!(Entry, data)
}

/// How the store came up.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Opened {
    /// What was there was a store, and is kept: this is its boot number.
    Kept(u32),
    /// There was nothing to keep, and it's empty, with the new key.
    Formatted,
}

pub struct Its<'a> {
    image: &'a mut Image,
}

impl<'a> Its<'a> {
    /// The store in `image`, kept if it's one, or else made empty with `new_huk` as its hardware
    /// unique key.
    pub fn open(image: &'a mut Image, new_huk: &[u8; 32]) -> (Self, Opened) {
        let valid = image.magic == MAGIC && image.version == VERSION && image.digest == image.compute_digest();
        let opened = if valid {
            image.boots = image.boots.wrapping_add(1);
            Opened::Kept(image.boots)
        } else {
            for entry in image.entries.iter_mut() {
                entry.data.zeroize();
                entry.used = 0;
            }
            image.magic = MAGIC;
            image.version = VERSION;
            image.huk = *new_huk;
            image.boots = 0;
            Opened::Formatted
        };
        let mut its = Self { image };
        its.commit();
        (its, opened)
    }

    pub fn into_image(self) -> &'a mut Image {
        self.image
    }

    fn commit(&mut self) {
        self.image.digest = self.image.compute_digest();
    }

    /// The key the device's other keys come from. On real hardware a fuse would hold it; here it's
    /// made when the store is, from the entropy that seeds everything else.
    pub fn huk(&self) -> &[u8; 32] {
        &self.image.huk
    }

    fn find(&self, owner: i32, uid: u64) -> Option<usize> {
        self.image
            .entries
            .iter()
            .position(|e| e.used != 0 && e.owner == owner && e.uid == uid)
    }

    /// Stores `data` under `uid`, replacing what's there unless that was written once.
    pub fn set(&mut self, owner: i32, uid: u64, flags: u32, data: &[u8]) -> Result<(), Status> {
        if uid == 0 && owner == OWNER_NONSECURE {
            return Err(Status::INVALID_ARGUMENT);
        }
        if flags & !storage_flags::ALL != 0 {
            return Err(Status::NOT_SUPPORTED);
        }
        if data.len() > MAX_DATA {
            return Err(Status::INSUFFICIENT_STORAGE);
        }
        let index = match self.find(owner, uid) {
            Some(index) if self.image.entries[index].flags & storage_flags::WRITE_ONCE != 0 => {
                return Err(Status::NOT_PERMITTED);
            }
            Some(index) => index,
            None => self
                .image
                .entries
                .iter()
                .position(|e| e.used == 0)
                .ok_or(Status::INSUFFICIENT_STORAGE)?,
        };
        let entry = &mut self.image.entries[index];
        entry.data.zeroize();
        entry.data[..data.len()].copy_from_slice(data);
        entry.used = 1;
        entry.owner = owner;
        entry.uid = uid;
        entry.flags = flags;
        entry.len = data.len() as u32;
        self.commit();
        Ok(())
    }

    /// Copies out what's stored under `uid` from `offset`, as much as `out` holds, and answers how
    /// much that was.
    pub fn get(&self, owner: i32, uid: u64, offset: usize, out: &mut [u8]) -> Result<usize, Status> {
        if uid == 0 && owner == OWNER_NONSECURE {
            return Err(Status::INVALID_ARGUMENT);
        }
        let entry = &self.image.entries[self.find(owner, uid).ok_or(Status::DOES_NOT_EXIST)?];
        let len = entry.len as usize;
        if offset > len {
            return Err(Status::INVALID_ARGUMENT);
        }
        let n = out.len().min(len - offset);
        out[..n].copy_from_slice(&entry.data[offset..offset + n]);
        Ok(n)
    }

    pub fn info(&self, owner: i32, uid: u64) -> Result<StorageInfo, Status> {
        if uid == 0 && owner == OWNER_NONSECURE {
            return Err(Status::INVALID_ARGUMENT);
        }
        let entry = &self.image.entries[self.find(owner, uid).ok_or(Status::DOES_NOT_EXIST)?];
        Ok(StorageInfo {
            capacity: entry.len,
            size: entry.len,
            flags: entry.flags,
        })
    }

    pub fn remove(&mut self, owner: i32, uid: u64) -> Result<(), Status> {
        if uid == 0 && owner == OWNER_NONSECURE {
            return Err(Status::INVALID_ARGUMENT);
        }
        let index = self.find(owner, uid).ok_or(Status::DOES_NOT_EXIST)?;
        let entry = &mut self.image.entries[index];
        if entry.flags & storage_flags::WRITE_ONCE != 0 {
            return Err(Status::NOT_PERMITTED);
        }
        entry.data.zeroize();
        entry.used = 0;
        entry.len = 0;
        self.commit();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::boxed::Box;

    fn image() -> &'static mut Image {
        Box::leak(Box::new(Image::zeroed()))
    }

    #[test]
    fn items_are_kept_and_owners_kept_apart() {
        let (mut its, opened) = Its::open(image(), &[7; 32]);
        assert_eq!(opened, Opened::Formatted);
        its.set(OWNER_NONSECURE, 5, 0, b"hello").unwrap();
        its.set(OWNER_KEYS, 5, 0, b"key").unwrap();
        let mut out = [0; 16];
        assert_eq!(its.get(OWNER_NONSECURE, 5, 0, &mut out), Ok(5));
        assert_eq!(&out[..5], b"hello");
        assert_eq!(its.get(OWNER_NONSECURE, 5, 3, &mut out), Ok(2));
        assert_eq!(&out[..2], b"lo");
        assert_eq!(its.get(OWNER_NONSECURE, 5, 6, &mut out), Err(Status::INVALID_ARGUMENT));
        assert_eq!(its.get(OWNER_KEYS, 5, 0, &mut out), Ok(3));
        assert_eq!(its.get(OWNER_NONSECURE, 0, 0, &mut out), Err(Status::INVALID_ARGUMENT));
        its.remove(OWNER_NONSECURE, 5).unwrap();
        assert_eq!(its.get(OWNER_NONSECURE, 5, 0, &mut out), Err(Status::DOES_NOT_EXIST));
        assert_eq!(its.get(OWNER_KEYS, 5, 0, &mut out), Ok(3));
    }

    #[test]
    fn written_once_stays() {
        let (mut its, _) = Its::open(image(), &[7; 32]);
        its.set(OWNER_NONSECURE, 9, storage_flags::WRITE_ONCE, b"once").unwrap();
        assert_eq!(its.set(OWNER_NONSECURE, 9, 0, b"twice"), Err(Status::NOT_PERMITTED));
        assert_eq!(its.remove(OWNER_NONSECURE, 9), Err(Status::NOT_PERMITTED));
        assert_eq!(its.set(OWNER_NONSECURE, 10, 1 << 7, b"x"), Err(Status::NOT_SUPPORTED));
        assert_eq!(
            its.set(OWNER_NONSECURE, 10, 0, &[0; MAX_DATA + 1]),
            Err(Status::INSUFFICIENT_STORAGE)
        );
    }

    #[test]
    fn a_store_outlives_a_reopening_and_garbage_does_not() {
        let image = image();
        let (mut its, _) = Its::open(image, &[7; 32]);
        its.set(OWNER_NONSECURE, 1, 0, b"kept").unwrap();
        let image = its.image;
        let (its, opened) = Its::open(image, &[8; 32]);
        assert_eq!(opened, Opened::Kept(1));
        assert_eq!(its.huk(), &[7; 32]);
        let mut out = [0; 4];
        assert_eq!(its.get(OWNER_NONSECURE, 1, 0, &mut out), Ok(4));
        let image = its.image;
        image.entries[0].data[0] ^= 1;
        let (its, opened) = Its::open(image, &[8; 32]);
        assert_eq!(opened, Opened::Formatted);
        assert_eq!(its.huk(), &[8; 32]);
        assert_eq!(its.get(OWNER_NONSECURE, 1, 0, &mut out), Err(Status::DOES_NOT_EXIST));
    }
}
