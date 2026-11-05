//! GAP's advertising data, Vol 3 Part C 11 and the Core Specification Supplement: a sequence of structures, each
//! a length, a type and that much data, put together for advertising and taken apart from a report.

use super::Buf;
use super::pdu::MAX_ADV_DATA;

pub mod ad {
    pub const FLAGS: u8 = 0x01;
    pub const UUID16_SOME: u8 = 0x02;
    pub const UUID16_ALL: u8 = 0x03;
    pub const NAME_SHORTENED: u8 = 0x08;
    pub const NAME_COMPLETE: u8 = 0x09;
    pub const APPEARANCE: u8 = 0x19;
    /// LE General Discoverable Mode, and BR/EDR not supported.
    pub const GENERAL_DISCOVERABLE: u8 = 0x06;
}

pub type AdData = Buf<MAX_ADV_DATA>;

/// Adds a structure, or returns false if it doesn't fit.
pub fn push(data: &mut AdData, kind: u8, value: &[u8]) -> bool {
    if data.len + 2 + value.len() > MAX_ADV_DATA {
        return false;
    }
    data.push(value.len() as u8 + 1);
    data.push(kind);
    data.extend(value)
}

/// Each structure's type and data, up to the first that's malformed.
pub fn structures(data: &[u8]) -> impl Iterator<Item = (u8, &[u8])> {
    let mut rest = data;
    core::iter::from_fn(move || {
        let (&len, tail) = rest.split_first()?;
        let len = usize::from(len);
        // A zero length ends the significant part, Vol 3 Part C 11.
        if len == 0 || tail.len() < len {
            rest = &[];
            return None;
        }
        let (kind, value) = (tail[0], &tail[1..len]);
        rest = &tail[len..];
        Some((kind, value))
    })
}

/// Whether the data lists a 16-bit service UUID.
pub fn has_uuid16(data: &[u8], uuid: u16) -> bool {
    structures(data).any(|(kind, value)| {
        (kind == ad::UUID16_SOME || kind == ad::UUID16_ALL)
            && value.len().is_multiple_of(2)
            && value.as_chunks::<2>().0.iter().any(|&c| u16::from_le_bytes(c) == uuid)
    })
}

/// The device's name, complete or shortened.
pub fn name(data: &[u8]) -> Option<&[u8]> {
    structures(data)
        .find(|&(kind, _)| kind == ad::NAME_COMPLETE || kind == ad::NAME_SHORTENED)
        .map(|(_, v)| v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_is_built_and_found_again() {
        let mut d = AdData::new();
        assert!(push(&mut d, ad::FLAGS, &[ad::GENERAL_DISCOVERABLE]));
        assert!(push(&mut d, ad::UUID16_ALL, &[0x0d, 0x18, 0x0f, 0x18]));
        assert!(push(&mut d, ad::NAME_COMPLETE, b"Hermes HR"));
        assert_eq!(d.len, 3 + 6 + 11);
        assert!(has_uuid16(d.as_slice(), 0x180f));
        assert!(!has_uuid16(d.as_slice(), 0x180a));
        assert_eq!(name(d.as_slice()), Some(&b"Hermes HR"[..]));
        assert!(!push(&mut d, ad::NAME_SHORTENED, b"twelve bytes"), "past 31 bytes");
    }

    #[test]
    fn malformed_data_ends_where_it_goes_wrong() {
        // Zephyr's heart-rate peripheral's: flags, then three UUIDs.
        let zephyr = [2, 1, 6, 7, 3, 0x0d, 0x18, 0x0f, 0x18, 0x0a, 0x18];
        assert!(has_uuid16(&zephyr, 0x180d));
        assert_eq!(
            structures(&[2, 1, 6, 9, 3, 0x0d]).count(),
            1,
            "the second runs past the end"
        );
        assert!(!has_uuid16(&[4, 3, 0x0d, 0x18, 0x0f], 0x180d), "an odd length of UUIDs");
        assert_eq!(
            structures(&[2, 1, 6, 0, 3, 3, 0x0d, 0x18]).count(),
            1,
            "nothing after a zero length"
        );
    }
}
