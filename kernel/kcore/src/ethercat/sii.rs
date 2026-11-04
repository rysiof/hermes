//! The slave information interface: each slave's EEPROM, in 16-bit words, ETG.2010. A configuration area
//! of 8 words with a checksum, the identity, and then categories of a type and a length: strings, general
//! information, FMMUs, sync managers and PDOs, until one of type 0xFFFF.

/// Where the identity is, in words.
pub const VENDOR: u16 = 0x0008;
pub const PRODUCT: u16 = 0x000a;
pub const REVISION: u16 = 0x000c;
pub const SERIAL: u16 = 0x000e;
/// Where the categories start.
pub const CATEGORIES: u16 = 0x0040;

pub const STRINGS: u16 = 10;
pub const GENERAL: u16 = 30;
pub const FMMU: u16 = 40;
pub const SYNCM: u16 = 41;
pub const TXPDO: u16 = 50;
pub const RXPDO: u16 = 51;
pub const END: u16 = 0xffff;

/// The checksum of the configuration area's first 14 bytes, which its 15th holds: x^8 + x^2 + x + 1, from
/// 0xFF.
pub fn crc8(data: &[u8]) -> u8 {
    data.iter().fold(0xff, |crc, byte| {
        let mut crc = crc ^ byte;
        for _ in 0..8 {
            crc = if crc & 0x80 != 0 { crc << 1 ^ 0x07 } else { crc << 1 };
        }
        crc
    })
}

/// Whether the configuration area's checksum is right.
pub fn config_ok(area: &[u8; 16]) -> bool {
    crc8(&area[..14]) == area[14]
}

/// What a sync manager is for, by the SyncM category's type.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SmKind {
    Unused,
    MailboxOut,
    MailboxIn,
    Outputs,
    Inputs,
}

/// A sync manager, as the SII has it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct SyncM {
    pub start: u16,
    pub length: u16,
    pub control: u8,
    pub enable: u8,
    pub kind: SmKind,
}

impl SyncM {
    pub const NONE: Self = Self {
        start: 0,
        length: 0,
        control: 0,
        enable: 0,
        kind: SmKind::Unused,
    };

    /// The 8 bytes of its registers at 0x0800 + 8n: start, length, control, status, activate, PDI control.
    pub fn registers(&self) -> [u8; 8] {
        let start = self.start.to_le_bytes();
        let length = self.length.to_le_bytes();
        [start[0], start[1], length[0], length[1], self.control, 0, 1, 0]
    }
}

/// The sync managers of a SyncM category's data, 8 bytes each, as many as `out` holds.
pub fn sync_managers(data: &[u8], out: &mut [SyncM]) -> usize {
    let mut count = 0;
    for (chunk, slot) in data.as_chunks::<8>().0.iter().zip(out.iter_mut()) {
        *slot = SyncM {
            start: u16::from_le_bytes([chunk[0], chunk[1]]),
            length: u16::from_le_bytes([chunk[2], chunk[3]]),
            control: chunk[4],
            enable: chunk[6],
            kind: match chunk[7] {
                1 => SmKind::MailboxOut,
                2 => SmKind::MailboxIn,
                3 => SmKind::Outputs,
                4 => SmKind::Inputs,
                _ => SmKind::Unused,
            },
        };
        count += 1;
    }
    count
}

/// The `index`th string of a strings category, from 1, as ETG.2010 counts them.
pub fn string(data: &[u8], index: u8) -> Option<&[u8]> {
    let count = *data.first()?;
    if index == 0 || index > count {
        return None;
    }
    let mut at = 1;
    for n in 1..=index {
        let length = usize::from(*data.get(at)?);
        let text = data.get(at + 1..at + 1 + length)?;
        if n == index {
            return Some(text);
        }
        at += 1 + length;
    }
    None
}

/// The bits a PDO category's PDOs carry: each PDO's entries' lengths, summed.
pub fn pdo_bits(data: &[u8]) -> u32 {
    let mut at = 0;
    let mut bits = 0;
    while let Some(header) = data.get(at..at + 8) {
        let entries = usize::from(header[2]);
        at += 8;
        for _ in 0..entries {
            let Some(entry) = data.get(at..at + 8) else {
                return bits;
            };
            bits += u32::from(entry[5]);
            at += 8;
        }
    }
    bits
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_crc_over_itself_and_its_crc_is_zero() {
        let area = [
            0x05, 0x00, 0x00, 0x0c, 0x80, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        ];
        let crc = crc8(&area);
        let mut whole = [0u8; 15];
        whole[..14].copy_from_slice(&area);
        whole[14] = crc;
        assert_eq!(crc8(&whole), 0);
        let mut words = [0u8; 16];
        words[..15].copy_from_slice(&whole);
        assert!(config_ok(&words));
        words[3] ^= 1;
        assert!(!config_ok(&words));
        // Its value over "123456789", which the Python simulator's CRC, written separately, agrees with.
        assert_eq!(crc8(b"123456789"), 0xfb);
    }

    #[test]
    fn sync_managers_as_the_category_lays_them_out() {
        let data = [
            0x00, 0x10, 0x02, 0x00, 0x64, 0x00, 0x01, 0x03, 0x00, 0x11, 0x04, 0x00, 0x20, 0x00, 0x01, 0x04,
        ];
        let mut out = [SyncM::NONE; 4];
        assert_eq!(sync_managers(&data, &mut out), 2);
        assert_eq!(
            out[0],
            SyncM {
                start: 0x1000,
                length: 2,
                control: 0x64,
                enable: 1,
                kind: SmKind::Outputs
            }
        );
        assert_eq!(out[1].kind, SmKind::Inputs);
        assert_eq!(out[1].registers(), [0x00, 0x11, 0x04, 0x00, 0x20, 0x00, 0x01, 0x00]);
    }

    #[test]
    fn strings_are_counted_from_one() {
        let data = [2, 3, b'o', b'n', b'e', 3, b't', b'w', b'o'];
        assert_eq!(string(&data, 1), Some(&b"one"[..]));
        assert_eq!(string(&data, 2), Some(&b"two"[..]));
        assert_eq!(string(&data, 0), None);
        assert_eq!(string(&data, 3), None);
        assert_eq!(string(&[2, 9, b'x'], 1), None, "shorter than it says");
    }

    #[test]
    fn pdo_bits_are_the_entries_lengths() {
        // A PDO with two entries, of 16 and 8 bits.
        let data = [
            0x00, 0x1a, 2, 3, 0, 0, 0, 0, 0x00, 0x60, 1, 0, 6, 16, 0, 0, 0x00, 0x60, 2, 0, 5, 8, 0, 0,
        ];
        assert_eq!(pdo_bits(&data), 24);
        assert_eq!(pdo_bits(&data[..12]), 0);
    }
}
