//! Retention areas, as Zephyr's `subsys/retention` has them: a piece of memory that survives a reset,
//! with a prefix that says something was put there and a checksum that says it's still whole.
//!
//! ```text
//! | prefix (any length, maybe none) | data | checksum (0, 1, 2 or 4 bytes, little-endian) |
//! ```
//!
//! The checksum covers the data alone: CRC-8 with polynomial 0x12, CRC-16/ITU-T or CRC-32/IEEE, as its
//! size says, each starting from zero, as Zephyr's does. An area is valid when its prefix is there and its
//! checksum matches; one with neither can't say, and [`Area::is_valid`] says so. Writing puts the data
//! down first, then the prefix, then the checksum, so that a reset in the middle leaves an area that
//! isn't valid, rather than one that's valid with half of its data.

use crate::crc::{crc8, crc16_itu_t, crc32_ieee_update};

/// Memory that's kept across a reset, as bytes at offsets: what Zephyr's `retained_mem` drivers are.
pub trait Retained {
    fn size(&self) -> usize;
    fn read(&mut self, offset: usize, out: &mut [u8]);
    fn write(&mut self, offset: usize, bytes: &[u8]);
}

/// Why an operation on an area didn't happen.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RetentionError {
    /// Past the end of the area's data.
    OutOfRange,
    /// With no prefix and no checksum, there's nothing to tell valid from not: Zephyr's `-ENOTSUP`.
    NotSupported,
}

/// An area, as its devicetree node describes it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Area {
    /// Where it starts in the retained memory.
    pub offset: usize,
    /// All of it, prefix and checksum included.
    pub size: usize,
    pub prefix: &'static [u8],
    /// 0, 1, 2 or 4.
    pub checksum: usize,
}

impl Area {
    /// An area, or `None` if it doesn't make sense: an unknown checksum, or no room for any data.
    pub const fn new(offset: usize, size: usize, prefix: &'static [u8], checksum: usize) -> Option<Self> {
        if !matches!(checksum, 0 | 1 | 2 | 4) || prefix.len() + checksum >= size {
            return None;
        }
        Some(Self {
            offset,
            size,
            prefix,
            checksum,
        })
    }

    /// How much data it holds.
    pub const fn data_size(&self) -> usize {
        self.size - self.prefix.len() - self.checksum
    }

    fn data_start(&self) -> usize {
        self.offset + self.prefix.len()
    }

    fn checksum_of(&self, memory: &mut impl Retained) -> u32 {
        let mut crc = 0u32;
        let mut piece = [0; 32];
        let mut at = 0;
        while at < self.data_size() {
            let length = piece.len().min(self.data_size() - at);
            memory.read(self.data_start() + at, &mut piece[..length]);
            crc = match self.checksum {
                1 => u32::from(crc8(0x12, crc as u8, false, &piece[..length])),
                2 => u32::from(crc16_itu_t(crc as u16, &piece[..length])),
                _ => crc32_ieee_update(crc, &piece[..length]),
            };
            at += length;
        }
        crc
    }

    fn stored_checksum(&self, memory: &mut impl Retained) -> u32 {
        let mut bytes = [0; 4];
        memory.read(self.offset + self.size - self.checksum, &mut bytes[..self.checksum]);
        u32::from_le_bytes(bytes)
    }

    /// Whether the prefix is there and the checksum matches. Zephyr's `retention_is_valid`.
    pub fn is_valid(&self, memory: &mut impl Retained) -> Result<bool, RetentionError> {
        if self.prefix.is_empty() && self.checksum == 0 {
            return Err(RetentionError::NotSupported);
        }
        let mut piece = [0; 16];
        for (index, expected) in self.prefix.chunks(piece.len()).enumerate() {
            memory.read(self.offset + index * piece.len(), &mut piece[..expected.len()]);
            if piece[..expected.len()] != *expected {
                return Ok(false);
            }
        }
        if self.checksum != 0 && self.checksum_of(memory) != self.stored_checksum(memory) {
            return Ok(false);
        }
        Ok(true)
    }

    fn check(&self, offset: usize, length: usize) -> Result<(), RetentionError> {
        match offset.checked_add(length) {
            Some(end) if end <= self.data_size() => Ok(()),
            _ => Err(RetentionError::OutOfRange),
        }
    }

    /// Copies data out, valid or not. Zephyr's `retention_read`.
    pub fn read(&self, memory: &mut impl Retained, offset: usize, out: &mut [u8]) -> Result<(), RetentionError> {
        self.check(offset, out.len())?;
        memory.read(self.data_start() + offset, out);
        Ok(())
    }

    /// Copies data in, then the prefix, then the checksum of all the data. Zephyr's `retention_write`.
    pub fn write(&self, memory: &mut impl Retained, offset: usize, bytes: &[u8]) -> Result<(), RetentionError> {
        self.check(offset, bytes.len())?;
        memory.write(self.data_start() + offset, bytes);
        memory.write(self.offset, self.prefix);
        if self.checksum != 0 {
            let crc = self.checksum_of(memory).to_le_bytes();
            memory.write(self.offset + self.size - self.checksum, &crc[..self.checksum]);
        }
        Ok(())
    }

    /// Zeroes all of it, prefix and checksum included, so that it's no longer valid. Zephyr's
    /// `retention_clear`.
    pub fn clear(&self, memory: &mut impl Retained) {
        let zeroes = [0; 32];
        let mut at = 0;
        while at < self.size {
            let length = zeroes.len().min(self.size - at);
            memory.write(self.offset + at, &zeroes[..length]);
            at += length;
        }
    }
}

/// Zephyr's `enum BOOT_MODE_TYPES`.
pub mod boot_mode {
    pub const NORMAL: u8 = 0;
    pub const BOOTLOADER: u8 = 1;
}

/// Whether an area says this boot mode, as Zephyr's `bootmode_check` decides: its first byte of data
/// is the mode, and if the area can tell valid from not, it has to be valid.
pub fn boot_mode_is(area: &Area, memory: &mut impl Retained, mode: u8) -> bool {
    match area.is_valid(memory) {
        Ok(true) | Err(RetentionError::NotSupported) => {
            let mut stored = [0];
            area.read(memory, 0, &mut stored).is_ok() && stored[0] == mode
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec;
    use std::vec::Vec;

    struct Memory(Vec<u8>);

    impl Retained for Memory {
        fn size(&self) -> usize {
            self.0.len()
        }
        fn read(&mut self, offset: usize, out: &mut [u8]) {
            out.copy_from_slice(&self.0[offset..offset + out.len()]);
        }
        fn write(&mut self, offset: usize, bytes: &[u8]) {
            self.0[offset..offset + bytes.len()].copy_from_slice(bytes);
        }
    }

    const PREFIX: &[u8] = &[0x08, 0x04];

    #[test]
    fn the_layout_is_zephyrs() {
        // A boot mode area as Zephyr's samples have it: a two-byte prefix, a byte of data and a CRC-8.
        let area = Area::new(16, 4, PREFIX, 1).unwrap();
        let mut memory = Memory(vec![0; 32]);
        area.write(&mut memory, 0, &[boot_mode::BOOTLOADER]).unwrap();
        // CRC-8, polynomial 0x12, from zero, of the one byte 0x01, worked by hand: shifted left seven
        // times it's 0x80, and the eighth shift carries out its top bit, leaving the polynomial.
        assert_eq!(&memory.0[16..20], &[0x08, 0x04, 0x01, 0x12]);
        assert!(memory.0[..16].iter().chain(&memory.0[20..]).all(|byte| *byte == 0));
    }

    #[test]
    fn each_checksum_is_the_crc_its_size_says() {
        let data = b"123456789";
        for (size, expected) in [(2, u32::from(crc16_itu_t(0, data))), (4, crc32_ieee_update(0, data))] {
            let area = Area::new(0, data.len() + size, &[], size).unwrap();
            let mut memory = Memory(vec![0; 16]);
            area.write(&mut memory, 0, data).unwrap();
            let mut stored = [0; 4];
            stored[..size].copy_from_slice(&memory.0[data.len()..data.len() + size]);
            assert_eq!(u32::from_le_bytes(stored), expected);
        }
        // The published check values of these CRCs, for "123456789": XMODEM's for CRC-16/ITU-T from
        // zero, and CRC-32's.
        assert_eq!(crc16_itu_t(0, data), 0x31c3);
        assert_eq!(crc32_ieee_update(0, data), 0xcbf4_3926);
    }

    #[test]
    fn valid_only_with_its_prefix_and_checksum() {
        for checksum in [0, 1, 2, 4] {
            let area = Area::new(4, 24, PREFIX, checksum).unwrap();
            let mut memory = Memory(vec![0; 32]);
            assert_eq!(area.is_valid(&mut memory), Ok(false));
            area.write(&mut memory, 3, b"kept").unwrap();
            assert_eq!(area.is_valid(&mut memory), Ok(true));
            let mut back = [0; 4];
            area.read(&mut memory, 3, &mut back).unwrap();
            assert_eq!(&back, b"kept");
            for at in 4..28 {
                let mut damaged = Memory(memory.0.clone());
                damaged.0[at] ^= 0x10;
                let in_data = (6..28 - checksum).contains(&at);
                let in_prefix = at < 6;
                let in_checksum = at >= 28 - checksum;
                let found = area.is_valid(&mut damaged).unwrap();
                if in_prefix || (checksum != 0 && (in_data || in_checksum)) {
                    assert!(!found, "damage at {at} with a checksum of {checksum} went unnoticed");
                } else {
                    assert!(found);
                }
            }
            area.clear(&mut memory);
            assert_eq!(area.is_valid(&mut memory), Ok(false));
            assert!(memory.0.iter().all(|byte| *byte == 0));
        }
    }

    #[test]
    fn without_prefix_or_checksum_it_cant_say() {
        let area = Area::new(0, 8, &[], 0).unwrap();
        let mut memory = Memory(vec![0; 8]);
        assert_eq!(area.is_valid(&mut memory), Err(RetentionError::NotSupported));
        // So a boot mode in it is believed as it is.
        area.write(&mut memory, 0, &[boot_mode::BOOTLOADER]).unwrap();
        assert!(boot_mode_is(&area, &mut memory, boot_mode::BOOTLOADER));
    }

    #[test]
    fn out_of_range_is_refused_and_changes_nothing() {
        let area = Area::new(0, 8, PREFIX, 2).unwrap();
        assert_eq!(area.data_size(), 4);
        let mut memory = Memory(vec![0; 8]);
        assert_eq!(area.write(&mut memory, 1, &[1; 4]), Err(RetentionError::OutOfRange));
        assert_eq!(
            area.write(&mut memory, usize::MAX, &[1]),
            Err(RetentionError::OutOfRange)
        );
        assert!(memory.0.iter().all(|byte| *byte == 0));
        assert_eq!(area.read(&mut memory, 4, &mut [0]), Err(RetentionError::OutOfRange));
        assert!(Area::new(0, 3, PREFIX, 1).is_none(), "no room for data");
        assert!(Area::new(0, 8, PREFIX, 3).is_none(), "no such checksum");
    }

    #[test]
    fn a_boot_mode_is_set_checked_and_cleared() {
        let area = Area::new(0, 4, PREFIX, 1).unwrap();
        let mut memory = Memory(vec![0; 4]);
        assert!(
            !boot_mode_is(&area, &mut memory, boot_mode::NORMAL),
            "zeroes aren't a valid area"
        );
        area.write(&mut memory, 0, &[boot_mode::BOOTLOADER]).unwrap();
        assert!(boot_mode_is(&area, &mut memory, boot_mode::BOOTLOADER));
        assert!(!boot_mode_is(&area, &mut memory, boot_mode::NORMAL));
        memory.0[2] = boot_mode::NORMAL;
        assert!(
            !boot_mode_is(&area, &mut memory, boot_mode::NORMAL),
            "the checksum no longer matches"
        );
        area.clear(&mut memory);
        assert!(!boot_mode_is(&area, &mut memory, boot_mode::BOOTLOADER));
    }
}
