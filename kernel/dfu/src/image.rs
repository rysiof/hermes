//! MCUboot's image format, as `imgtool` makes it and MCUboot's `bootutil` reads it.
//!
//! ```text
//! offset 0            hdr_size           + img_size       + protect_tlv_size        + tlv_tot
//! [ header, 32 bytes, padded with 0xff ][ the image ][ protected TLVs (0x6908) ][ TLVs (0x6907) ]
//!  \_________________________ hashed by SHA-256, and that digest signed by Ed25519 _________/
//! ```
//!
//! The header, all little-endian: `ih_magic` 0x96f3b83d, `ih_load_addr`, `ih_hdr_size`, `ih_protect_tlv_size`,
//! `ih_img_size`, `ih_flags`, the version (`major` u8, `minor` u8, `revision` u16, `build_num` u32) and four
//! bytes of padding. Each TLV area starts with its magic and its whole length as two u16s, and each TLV is a
//! u16 type, a u16 length and its value. The unprotected area holds, in imgtool's order, `SHA256` (0x10) of
//! everything before it, `KEYHASH` (0x01), SHA-256 of the signer's public key as DER SubjectPublicKeyInfo,
//! and `ED25519` (0x24), the signature of that digest, as imgtool's `sign_digest` makes it and
//! `bootutil_verify_sig` checks it. The protected area, which the hash covers, has `SEC_CNT` (0x50) if the
//! image has a security counter.
//!
//! Only what Hermes boots is accepted: images loaded into RAM (`IMAGE_F_RAM_LOAD`, with their load address
//! in the header), unencrypted, signed with Ed25519. Everything read is checked against the slot's bounds
//! before it's used, as the slot's contents are the attacker's.

use hermes_crypto::ed25519::{self, SigningKey};
use hermes_crypto::hash::Sha256;
use hermes_kcore::storage::{Flash, StorageError};

pub const IMAGE_MAGIC: u32 = 0x96f3_b83d;
/// The header proper. `hdr_size` may be more, padded to align the image.
pub const HEADER_SIZE: usize = 32;
pub const TLV_INFO_MAGIC: u16 = 0x6907;
pub const TLV_PROT_INFO_MAGIC: u16 = 0x6908;
const TLV_INFO_SIZE: usize = 4;
const TLV_SIZE: usize = 4;

/// `ih_flags`.
pub mod flags {
    pub const PIC: u32 = 0x01;
    pub const ENCRYPTED_AES128: u32 = 0x04;
    pub const ENCRYPTED_AES256: u32 = 0x08;
    pub const NON_BOOTABLE: u32 = 0x10;
    pub const RAM_LOAD: u32 = 0x20;
    pub const ROM_FIXED: u32 = 0x100;
}

/// TLV types.
pub mod tlv {
    pub const KEYHASH: u16 = 0x01;
    pub const PUBKEY: u16 = 0x02;
    pub const SHA256: u16 = 0x10;
    pub const ED25519: u16 = 0x24;
    pub const SEC_CNT: u16 = 0x50;
}

/// An Ed25519 public key as DER SubjectPublicKeyInfo is this and then the key: what imgtool hashes for
/// `KEYHASH`, and what MCUboot keeps.
pub const ED25519_SPKI_PREFIX: [u8; 12] = [0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00];

/// An image's version. Downgrades are judged on the first three, as MCUboot does by default.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Version {
    pub major: u8,
    pub minor: u8,
    pub revision: u16,
    pub build: u32,
}

impl Version {
    pub const fn new(major: u8, minor: u8, revision: u16, build: u32) -> Self {
        Self {
            major,
            minor,
            revision,
            build,
        }
    }

    /// Ordered by major, minor and revision only.
    pub fn release(&self) -> (u8, u8, u16) {
        (self.major, self.minor, self.revision)
    }

    /// Parses `major.minor.revision`, with `+build` or `.build` after it if there is one, as imgtool does.
    pub fn parse(text: &str) -> Option<Self> {
        let (release, build) = match text.split_once('+') {
            Some((release, build)) => (release, Some(build)),
            None => (text, None),
        };
        let mut parts = release.split('.');
        let major = parts.next()?.parse().ok()?;
        let minor = parts.next().map_or(Some(0), |p| p.parse().ok())?;
        let revision = parts.next().map_or(Some(0), |p| p.parse().ok())?;
        let dotted_build = parts.next();
        if parts.next().is_some() || (dotted_build.is_some() && build.is_some()) {
            return None;
        }
        let build = match build.or(dotted_build) {
            Some(text) => text.parse().ok()?,
            None => 0,
        };
        Some(Self {
            major,
            minor,
            revision,
            build,
        })
    }
}

/// As Zephyr's `img_mgmt` writes it: `major.minor.revision`, and `.build` if that isn't 0.
impl core::fmt::Display for Version {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.revision)?;
        if self.build != 0 {
            write!(f, ".{}", self.build)?;
        }
        Ok(())
    }
}

/// Why an image isn't one to boot.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ImageError {
    /// No header there: erased flash, or anything else without the magic.
    NoImage,
    /// A header that can't be right: smaller than itself, or adding up to more than it can.
    BadHeader,
    /// Bigger than the slot has room for, leaving its trailer.
    TooBig,
    /// Flags this doesn't do: encrypted, not for RAM, not bootable.
    Unsupported,
    /// A TLV area that isn't one, or a TLV running past its end.
    BadTlv,
    /// No SHA-256 TLV, or none of the right size.
    NoHash,
    /// The SHA-256 TLV isn't the image's.
    BadHash,
    /// No key this trusts is named, by `KEYHASH` or `PUBKEY`.
    UnknownKey,
    /// No Ed25519 signature that the key made of the digest.
    BadSignature,
    /// Older than what's running, with downgrades refused.
    Downgrade,
    /// The flash wouldn't be read.
    Flash(StorageError),
}

impl From<StorageError> for ImageError {
    fn from(error: StorageError) -> Self {
        Self::Flash(error)
    }
}

/// An image's header, as read.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Header {
    pub load_addr: u32,
    pub hdr_size: u16,
    pub protect_tlv_size: u16,
    pub img_size: u32,
    pub flags: u32,
    pub version: Version,
    /// `ih_pad1`, which nothing reads but the hash covers.
    pub pad: u32,
}

fn u16_at(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([bytes[at], bytes[at + 1]])
}

fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

impl Header {
    /// What the bytes say, if they're a header at all. Nothing about the sizes is checked here but that
    /// the header has room for itself.
    pub fn parse(bytes: &[u8; HEADER_SIZE]) -> Result<Self, ImageError> {
        if u32_at(bytes, 0) != IMAGE_MAGIC {
            return Err(ImageError::NoImage);
        }
        let header = Self {
            load_addr: u32_at(bytes, 4),
            hdr_size: u16_at(bytes, 8),
            protect_tlv_size: u16_at(bytes, 10),
            img_size: u32_at(bytes, 12),
            flags: u32_at(bytes, 16),
            version: Version {
                major: bytes[20],
                minor: bytes[21],
                revision: u16_at(bytes, 22),
                build: u32_at(bytes, 24),
            },
            pad: u32_at(bytes, 28),
        };
        if (header.hdr_size as usize) < HEADER_SIZE {
            return Err(ImageError::BadHeader);
        }
        Ok(header)
    }

    pub fn to_bytes(&self) -> [u8; HEADER_SIZE] {
        let mut out = [0; HEADER_SIZE];
        out[0..4].copy_from_slice(&IMAGE_MAGIC.to_le_bytes());
        out[4..8].copy_from_slice(&self.load_addr.to_le_bytes());
        out[8..10].copy_from_slice(&self.hdr_size.to_le_bytes());
        out[10..12].copy_from_slice(&self.protect_tlv_size.to_le_bytes());
        out[12..16].copy_from_slice(&self.img_size.to_le_bytes());
        out[16..20].copy_from_slice(&self.flags.to_le_bytes());
        out[20] = self.version.major;
        out[21] = self.version.minor;
        out[22..24].copy_from_slice(&self.version.revision.to_le_bytes());
        out[24..28].copy_from_slice(&self.version.build.to_le_bytes());
        out[28..32].copy_from_slice(&self.pad.to_le_bytes());
        out
    }

    /// Where the image itself starts in the slot.
    pub fn body_offset(&self) -> usize {
        self.hdr_size as usize
    }

    /// Where the protected TLVs start, or the unprotected ones if there are none.
    pub fn body_end(&self) -> Option<usize> {
        (self.hdr_size as usize).checked_add(self.img_size as usize)
    }

    /// The end of what's hashed: where the unprotected TLVs start.
    pub fn hashed_end(&self) -> Option<usize> {
        self.body_end()?.checked_add(self.protect_tlv_size as usize)
    }
}

/// Reads the header at the start of a slot.
pub fn read_header<F: Flash>(slot: &mut F) -> Result<Header, ImageError> {
    let mut bytes = [0; HEADER_SIZE];
    slot.read(0, &mut bytes)?;
    Header::parse(&bytes)
}

/// The extent of a TLV area: where its TLVs start, and its end.
fn tlv_area<F: Flash>(slot: &mut F, at: usize, magic: u16, limit: usize) -> Result<(usize, usize), ImageError> {
    if at.checked_add(TLV_INFO_SIZE).is_none_or(|end| end > limit) {
        return Err(ImageError::BadTlv);
    }
    let mut info = [0; TLV_INFO_SIZE];
    slot.read(at, &mut info)?;
    if u16_at(&info, 0) != magic {
        return Err(ImageError::BadTlv);
    }
    let total = u16_at(&info, 2) as usize;
    let end = at + total;
    if total < TLV_INFO_SIZE || end > limit {
        return Err(ImageError::BadTlv);
    }
    Ok((at + TLV_INFO_SIZE, end))
}

/// The TLVs of an area, as (type, where its value is, its length), each checked to end inside the area.
fn for_each_tlv<F: Flash>(
    slot: &mut F,
    (mut at, end): (usize, usize),
    mut each: impl FnMut(&mut F, u16, usize, usize) -> Result<(), ImageError>,
) -> Result<(), ImageError> {
    while at < end {
        if at + TLV_SIZE > end {
            return Err(ImageError::BadTlv);
        }
        let mut head = [0; TLV_SIZE];
        slot.read(at, &mut head)?;
        let (kind, length) = (u16_at(&head, 0), u16_at(&head, 2) as usize);
        let value = at + TLV_SIZE;
        if value + length > end {
            return Err(ImageError::BadTlv);
        }
        each(slot, kind, value, length)?;
        at = value + length;
    }
    Ok(())
}

/// What an image that's been checked is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Checked {
    pub header: Header,
    /// Its SHA-256, which is what `img_mgmt` names it by.
    pub hash: [u8; 32],
    /// Header, image and both TLV areas: how much of the slot it takes.
    pub size: usize,
}

/// The layout of an image in a slot of `capacity` bytes: its header, and where the unprotected TLVs are,
/// with every size checked to fit.
pub fn layout<F: Flash>(slot: &mut F, capacity: usize) -> Result<(Header, (usize, usize)), ImageError> {
    let header = read_header(slot)?;
    let body_end = header.body_end().ok_or(ImageError::BadHeader)?;
    let hashed_end = header.hashed_end().ok_or(ImageError::BadHeader)?;
    if hashed_end > capacity {
        return Err(ImageError::TooBig);
    }
    if header.protect_tlv_size != 0 {
        let (_, end) = tlv_area(slot, body_end, TLV_PROT_INFO_MAGIC, hashed_end)?;
        if end != hashed_end {
            return Err(ImageError::BadTlv);
        }
    }
    let area = tlv_area(slot, hashed_end, TLV_INFO_MAGIC, capacity)?;
    Ok((header, area))
}

/// How much of a slot its image takes, if there's one there that adds up.
pub fn image_size<F: Flash>(slot: &mut F, capacity: usize) -> Result<usize, ImageError> {
    layout(slot, capacity).map(|(_, (_, end))| end)
}

/// The SHA-256 TLV's value, of the image in a slot, without checking it: for listing images.
pub fn stated_hash<F: Flash>(slot: &mut F, capacity: usize) -> Result<[u8; 32], ImageError> {
    let (_, area) = layout(slot, capacity)?;
    let mut found = None;
    for_each_tlv(slot, area, |slot, kind, at, length| {
        if kind == tlv::SHA256 && length == 32 && found.is_none() {
            let mut hash = [0; 32];
            slot.read(at, &mut hash)?;
            found = Some(hash);
        }
        Ok(())
    })?;
    found.ok_or(ImageError::NoHash)
}

/// The key's hash, as `KEYHASH` has it.
pub fn key_hash(public_key: &[u8; 32]) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update(&ED25519_SPKI_PREFIX);
    hash.update(public_key);
    hash.finish()
}

/// Where the image's own bytes are to be hashed from: the slot, or a copy already in RAM, which is what's
/// about to run, so that what's checked is what runs.
pub enum Body<'a> {
    InSlot,
    Loaded(&'a [u8]),
}

const CHUNK: usize = 256;

/// SHA-256 of a slot's bytes from `start` to `end`.
fn hash_slot<F: Flash>(slot: &mut F, hash: &mut Sha256, start: usize, end: usize) -> Result<(), ImageError> {
    let mut buffer = [0; CHUNK];
    let mut at = start;
    while at < end {
        let piece = CHUNK.min(end - at);
        slot.read(at, &mut buffer[..piece])?;
        hash.update(&buffer[..piece]);
        at += piece;
    }
    Ok(())
}

/// The digest an image's signature is of: header, image and protected TLVs.
pub fn digest<F: Flash>(slot: &mut F, header: &Header, body: &Body) -> Result<[u8; 32], ImageError> {
    let mut hash = Sha256::new();
    let body_start = header.body_offset();
    let body_end = header.body_end().ok_or(ImageError::BadHeader)?;
    let hashed_end = header.hashed_end().ok_or(ImageError::BadHeader)?;
    // The header as it was parsed, rather than as the slot says now.
    hash.update(&header.to_bytes());
    hash_slot(slot, &mut hash, HEADER_SIZE, body_start)?;
    match body {
        Body::InSlot => hash_slot(slot, &mut hash, body_start, body_end)?,
        Body::Loaded(bytes) => {
            if bytes.len() != header.img_size as usize {
                return Err(ImageError::BadHeader);
            }
            hash.update(bytes);
        }
    }
    hash_slot(slot, &mut hash, body_end, hashed_end)?;
    Ok(hash.finish())
}

/// Checks the hash of an image without its signature: for an upload, before the bootloader decides.
pub fn check_hash<F: Flash>(slot: &mut F, capacity: usize) -> Result<Checked, ImageError> {
    let (header, area) = layout(slot, capacity)?;
    let digest = digest(slot, &header, &Body::InSlot)?;
    let stated = stated_hash(slot, capacity)?;
    if digest != stated {
        return Err(ImageError::BadHash);
    }
    Ok(Checked {
        header,
        hash: digest,
        size: area.1,
    })
}

/// Checks that the image in `slot` is one to boot: its header, that it fits, its hash, and that `public_key`
/// signed it. With `Body::Loaded`, the image's own bytes are hashed from there rather than the slot.
pub fn validate<F: Flash>(
    slot: &mut F,
    capacity: usize,
    public_key: &[u8; 32],
    body: Body,
) -> Result<Checked, ImageError> {
    let (header, area) = layout(slot, capacity)?;
    if header.flags & (flags::ENCRYPTED_AES128 | flags::ENCRYPTED_AES256 | flags::NON_BOOTABLE) != 0
        || header.flags & flags::RAM_LOAD == 0
    {
        return Err(ImageError::Unsupported);
    }
    let digest = digest(slot, &header, &body)?;
    let wanted_key_hash = key_hash(public_key);
    let mut hash_ok = None;
    let mut key_named = false;
    let mut signed = false;
    for_each_tlv(slot, area, |slot, kind, at, length| {
        match kind {
            tlv::SHA256 => {
                if length != 32 {
                    return Err(ImageError::NoHash);
                }
                let mut stated = [0; 32];
                slot.read(at, &mut stated)?;
                // Every hash there has to be right, not just one of them.
                hash_ok = Some(hash_ok.unwrap_or(true) && stated == digest);
            }
            tlv::KEYHASH if length == 32 => {
                let mut stated = [0; 32];
                slot.read(at, &mut stated)?;
                key_named |= stated == wanted_key_hash;
            }
            tlv::PUBKEY if length == ED25519_SPKI_PREFIX.len() + 32 => {
                let mut stated = [0; ED25519_SPKI_PREFIX.len() + 32];
                slot.read(at, &mut stated)?;
                key_named |= stated[..12] == ED25519_SPKI_PREFIX && stated[12..] == *public_key;
            }
            // A signature only counts once the key it's by has been named, as in MCUboot.
            tlv::ED25519 if length == ed25519::SIGNATURE_LEN && key_named && hash_ok == Some(true) => {
                let mut signature = [0; ed25519::SIGNATURE_LEN];
                slot.read(at, &mut signature)?;
                signed |= ed25519::verify(public_key, &digest, &signature).is_ok();
            }
            _ => {}
        }
        Ok(())
    })?;
    match hash_ok {
        None => Err(ImageError::NoHash),
        Some(false) => Err(ImageError::BadHash),
        Some(true) if !key_named => Err(ImageError::UnknownKey),
        Some(true) if !signed => Err(ImageError::BadSignature),
        Some(true) => Ok(Checked {
            header,
            hash: digest,
            size: area.1,
        }),
    }
}

/// What to make an image with.
#[derive(Clone, Copy, Debug)]
pub struct Build {
    pub version: Version,
    pub load_addr: u32,
    /// At least `HEADER_SIZE`; the rest of it is 0xff, as imgtool's `--pad-header` leaves it.
    pub header_size: u16,
    /// Becomes a protected `SEC_CNT` TLV.
    pub security_counter: Option<u32>,
    /// Added to `RAM_LOAD`, which is always there.
    pub extra_flags: u32,
}

/// How long an image of `body_len` bytes comes to, signed.
pub fn signed_len(body_len: usize, build: &Build) -> usize {
    let protected = if build.security_counter.is_some() {
        TLV_INFO_SIZE + TLV_SIZE + 4
    } else {
        0
    };
    build.header_size as usize + body_len + protected + TLV_INFO_SIZE + (TLV_SIZE + 32) * 2 + TLV_SIZE + 64
}

/// Makes a signed image of `body` in `out`, as imgtool's `sign` would with the same key and options, byte
/// for byte: Ed25519 is deterministic. Returns its length.
pub fn sign(out: &mut [u8], body: &[u8], build: &Build, key: &SigningKey) -> Result<usize, ImageError> {
    let length = signed_len(body.len(), build);
    let header_size = build.header_size as usize;
    if header_size < HEADER_SIZE || out.len() < length || u32::try_from(body.len()).is_err() {
        return Err(ImageError::BadHeader);
    }
    let protected: usize = if build.security_counter.is_some() {
        TLV_INFO_SIZE + TLV_SIZE + 4
    } else {
        0
    };
    let header = Header {
        load_addr: build.load_addr,
        hdr_size: build.header_size,
        protect_tlv_size: protected as u16,
        img_size: body.len() as u32,
        flags: flags::RAM_LOAD | build.extra_flags,
        version: build.version,
        pad: 0,
    };
    out[..HEADER_SIZE].copy_from_slice(&header.to_bytes());
    out[HEADER_SIZE..header_size].fill(0xff);
    out[header_size..header_size + body.len()].copy_from_slice(body);
    let mut at = header_size + body.len();
    let mut put = |at: &mut usize, bytes: &[u8]| {
        out[*at..*at + bytes.len()].copy_from_slice(bytes);
        *at += bytes.len();
    };
    if let Some(counter) = build.security_counter {
        put(&mut at, &TLV_PROT_INFO_MAGIC.to_le_bytes());
        put(&mut at, &(protected as u16).to_le_bytes());
        put(&mut at, &tlv::SEC_CNT.to_le_bytes());
        put(&mut at, &4u16.to_le_bytes());
        put(&mut at, &counter.to_le_bytes());
    }
    let hashed_end = at;
    let digest = Sha256::digest(&out[..hashed_end]);
    let signature = key.sign(&digest);
    let tlv_total = (length - hashed_end) as u16;
    let mut put = |at: &mut usize, bytes: &[u8]| {
        out[*at..*at + bytes.len()].copy_from_slice(bytes);
        *at += bytes.len();
    };
    put(&mut at, &TLV_INFO_MAGIC.to_le_bytes());
    put(&mut at, &tlv_total.to_le_bytes());
    put(&mut at, &tlv::SHA256.to_le_bytes());
    put(&mut at, &32u16.to_le_bytes());
    put(&mut at, &digest);
    put(&mut at, &tlv::KEYHASH.to_le_bytes());
    put(&mut at, &32u16.to_le_bytes());
    put(&mut at, &key_hash(&key.public_key()));
    put(&mut at, &tlv::ED25519.to_le_bytes());
    put(&mut at, &64u16.to_le_bytes());
    put(&mut at, &signature);
    debug_assert_eq!(at, length);
    Ok(length)
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use hermes_kcore::storage::sim::SimFlash;
    use std::vec;
    use std::vec::Vec;

    const BUILD: Build = Build {
        version: Version::new(1, 2, 3, 4),
        load_addr: 0x4000_0000,
        header_size: 32,
        security_counter: None,
        extra_flags: 0,
    };

    fn key() -> SigningKey {
        SigningKey::from_seed(&[7; 32])
    }

    fn signed(body: &[u8], build: &Build) -> Vec<u8> {
        let mut out = vec![0; signed_len(body.len(), build)];
        let length = sign(&mut out, body, build, &key()).unwrap();
        assert_eq!(length, out.len());
        out
    }

    fn slot(image: &[u8]) -> SimFlash<Vec<u8>> {
        let mut flash = SimFlash::new(vec![0; 64 * 1024], 4096, 4);
        let mut padded = image.to_vec();
        padded.resize(image.len().next_multiple_of(4), 0xff);
        flash.write(0, &padded).unwrap();
        flash
    }

    fn check(image: &[u8]) -> Result<Checked, ImageError> {
        validate(&mut slot(image), 60 * 1024, &key().public_key(), Body::InSlot)
    }

    #[test]
    fn versions_read_as_imgtool_writes_them() {
        assert_eq!(Version::parse("1.2.3+4"), Some(Version::new(1, 2, 3, 4)));
        assert_eq!(Version::parse("1.2.3.4"), Some(Version::new(1, 2, 3, 4)));
        assert_eq!(Version::parse("1.2"), Some(Version::new(1, 2, 0, 0)));
        assert_eq!(Version::parse("1.2.3.4+5"), None);
        assert_eq!(Version::parse("256.0.0"), None);
        assert_eq!(std::format!("{}", Version::new(1, 2, 3, 0)), "1.2.3");
        assert_eq!(std::format!("{}", Version::new(1, 2, 3, 9)), "1.2.3.9");
    }

    #[test]
    fn a_signed_image_is_valid() {
        let body: Vec<u8> = (0..1000u32).map(|i| i as u8).collect();
        let image = signed(&body, &BUILD);
        let checked = check(&image).unwrap();
        assert_eq!(checked.header.version, BUILD.version);
        assert_eq!(checked.header.img_size, 1000);
        assert_eq!(checked.size, image.len());
        assert_eq!(checked.hash, Sha256::digest(&image[..32 + 1000]));
        // And from RAM.
        let loaded = validate(&mut slot(&image), 60 * 1024, &key().public_key(), Body::Loaded(&body)).unwrap();
        assert_eq!(loaded, checked);
    }

    #[test]
    fn a_copy_in_ram_that_differs_is_refused() {
        let body = vec![0x5a; 500];
        let image = signed(&body, &BUILD);
        let mut changed = body.clone();
        changed[499] ^= 1;
        let result = validate(
            &mut slot(&image),
            60 * 1024,
            &key().public_key(),
            Body::Loaded(&changed),
        );
        assert_eq!(result, Err(ImageError::BadHash));
    }

    #[test]
    fn every_bit_of_what_is_hashed_counts() {
        let body = vec![0x11; 64];
        let image = signed(
            &body,
            &Build {
                security_counter: Some(9),
                header_size: 64,
                ..BUILD
            },
        );
        assert!(check(&image).is_ok());
        let hashed_end = 64 + 64 + 12;
        for byte in 0..hashed_end {
            for bit in [0, 7] {
                let mut changed = image.clone();
                changed[byte] ^= 1 << bit;
                assert!(check(&changed).is_err(), "byte {byte} bit {bit}");
            }
        }
    }

    #[test]
    fn signatures_by_others_are_refused() {
        let body = vec![1; 100];
        let mut out = vec![0; signed_len(100, &BUILD)];
        sign(&mut out, &body, &BUILD, &SigningKey::from_seed(&[8; 32])).unwrap();
        assert_eq!(check(&out), Err(ImageError::UnknownKey));
        // The right key's hash in front of another's signature.
        let mut forged = out.clone();
        let mine = key_hash(&key().public_key());
        let at = out.len() - 64 - 4 - 32;
        forged[at..at + 32].copy_from_slice(&mine);
        assert_eq!(check(&forged), Err(ImageError::BadSignature));
        // A signature changed.
        let mut changed = signed(&body, &BUILD);
        let last = changed.len() - 1;
        changed[last] ^= 0x80;
        assert_eq!(check(&changed), Err(ImageError::BadSignature));
    }

    #[test]
    fn what_is_not_bootable_here_is_refused() {
        let body = vec![1; 100];
        for extra in [flags::NON_BOOTABLE, flags::ENCRYPTED_AES128, flags::ENCRYPTED_AES256] {
            let image = signed(
                &body,
                &Build {
                    extra_flags: extra,
                    ..BUILD
                },
            );
            assert_eq!(check(&image), Err(ImageError::Unsupported));
        }
        let mut no_ram = signed(&body, &BUILD);
        no_ram[16] &= !(flags::RAM_LOAD as u8);
        assert_eq!(check(&no_ram), Err(ImageError::Unsupported));
    }

    #[test]
    fn sizes_that_go_past_the_slot_are_refused() {
        let body = vec![1; 100];
        let image = signed(&body, &BUILD);
        let mut huge = image.clone();
        huge[12..16].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(check(&huge), Err(ImageError::TooBig));
        let mut small_header = image.clone();
        small_header[8..10].copy_from_slice(&8u16.to_le_bytes());
        assert_eq!(check(&small_header), Err(ImageError::BadHeader));
        // A TLV area that says it's longer than the slot.
        let mut long = image.clone();
        let info = 32 + 100;
        long[info + 2..info + 4].copy_from_slice(&u16::MAX.to_le_bytes());
        assert_eq!(
            validate(&mut slot(&long), 32 + 100 + 1000, &key().public_key(), Body::InSlot),
            Err(ImageError::BadTlv)
        );
        // A TLV running past the end of its area.
        let mut past = image.clone();
        let sha_len = info + 4 + 2;
        past[sha_len..sha_len + 2].copy_from_slice(&200u16.to_le_bytes());
        assert_eq!(check(&past), Err(ImageError::BadTlv));
        // One that fits exactly is fine, and a byte less isn't.
        assert!(validate(&mut slot(&image), image.len(), &key().public_key(), Body::InSlot).is_ok());
        assert_eq!(
            validate(&mut slot(&image), image.len() - 1, &key().public_key(), Body::InSlot),
            Err(ImageError::BadTlv)
        );
    }

    #[test]
    fn nothing_there_is_no_image() {
        assert_eq!(check(&[]), Err(ImageError::NoImage));
        assert_eq!(check(&[0; 64]), Err(ImageError::NoImage));
    }

    #[test]
    fn the_hash_alone_is_checked_for_uploads() {
        let body = vec![3; 300];
        let image = signed(&body, &BUILD);
        let checked = check_hash(&mut slot(&image), 60 * 1024).unwrap();
        assert_eq!(checked.size, image.len());
        assert_eq!(stated_hash(&mut slot(&image), 60 * 1024), Ok(checked.hash));
        let mut changed = image.clone();
        changed[100] ^= 1;
        assert_eq!(check_hash(&mut slot(&changed), 60 * 1024), Err(ImageError::BadHash));
    }

    #[test]
    fn the_key_hash_is_of_the_der_key() {
        // The SPKI for RFC 8032's first test key, as OpenSSL writes it.
        let public = [
            0xd7, 0x5a, 0x98, 0x01, 0x82, 0xb1, 0x0a, 0xb7, 0xd5, 0x4b, 0xfe, 0xd3, 0xc9, 0x64, 0x07, 0x3a, 0x0e, 0xe1,
            0x72, 0xf3, 0xda, 0xa6, 0x23, 0x25, 0xaf, 0x02, 0x1a, 0x68, 0xf7, 0x07, 0x51, 0x1a,
        ];
        let mut der = ED25519_SPKI_PREFIX.to_vec();
        der.extend_from_slice(&public);
        assert_eq!(key_hash(&public), Sha256::digest(&der));
        assert_eq!(der.len(), 44);
    }
}
