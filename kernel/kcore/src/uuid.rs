//! UUIDs, as RFC 9562 has them, after Zephyr's `lib/uuid`: reading and writing the text form, and making
//! random ones. Where the randomness comes from is the caller's to choose, and `hermes::random` isn't
//! good enough if they have to be unguessable.

/// The 16 bytes, in the order the text has them.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct Uuid(pub [u8; 16]);

/// The length of the text form.
pub const TEXT_LEN: usize = 36;

const HYPHENS: [usize; 4] = [8, 13, 18, 23];

impl Uuid {
    /// Reads `xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx`, in either case.
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.as_bytes();
        if text.len() != TEXT_LEN {
            return None;
        }
        let mut bytes = [0; 16];
        let mut high = None;
        let mut out = 0;
        for (at, byte) in text.iter().enumerate() {
            if HYPHENS.contains(&at) {
                if *byte != b'-' {
                    return None;
                }
                continue;
            }
            let value = crate::hex::digit_value(*byte)?;
            match high.take() {
                None => high = Some(value),
                Some(first) => {
                    bytes[out] = first << 4 | value;
                    out += 1;
                }
            }
        }
        Some(Self(bytes))
    }

    /// Writes the text form, in lower case.
    pub fn format(&self, out: &mut [u8; TEXT_LEN]) {
        let mut bytes = self.0.iter();
        let mut at = 0;
        while at < TEXT_LEN {
            if HYPHENS.contains(&at) {
                out[at] = b'-';
                at += 1;
            } else {
                let byte = bytes.next().copied().unwrap_or(0);
                out[at] = crate::hex::digit(byte >> 4);
                out[at + 1] = crate::hex::digit(byte);
                at += 2;
            }
        }
    }

    /// Version 4, from 16 random bytes, with the six bits that say what it is set over them.
    pub const fn v4(mut random: [u8; 16]) -> Self {
        random[6] = random[6] & 0x0f | 0x40;
        random[8] = random[8] & 0x3f | 0x80;
        Self(random)
    }

    /// The number in the top four bits of byte 6.
    pub const fn version(&self) -> u8 {
        self.0[6] >> 4
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEXT: &str = "6ba7b810-9dad-11d1-80b4-00c04fd430c8";
    const BYTES: [u8; 16] = [
        0x6b, 0xa7, 0xb8, 0x10, 0x9d, 0xad, 0x11, 0xd1, 0x80, 0xb4, 0x00, 0xc0, 0x4f, 0xd4, 0x30, 0xc8,
    ];

    #[test]
    fn there_and_back() {
        let uuid = Uuid::parse(TEXT).unwrap();
        assert_eq!(uuid, Uuid(BYTES));
        assert_eq!(uuid.version(), 1);
        let mut out = [0; TEXT_LEN];
        uuid.format(&mut out);
        assert_eq!(&out, TEXT.as_bytes());
        assert_eq!(Uuid::parse("6BA7B810-9DAD-11D1-80B4-00C04FD430C8"), Some(uuid));
    }

    #[test]
    fn what_isnt_one() {
        for bad in [
            "",
            "6ba7b810-9dad-11d1-80b4-00c04fd430c",
            "6ba7b810-9dad-11d1-80b4-00c04fd430c80",
            "6ba7b810x9dad-11d1-80b4-00c04fd430c8",
            "6ba7b810-9dad-11d1-80b4x00c04fd430c8",
            "6ba7b81g-9dad-11d1-80b4-00c04fd430c8",
            "6ba7b810-9dad-11d1-80b4-00c04fd430-8",
            "6ba7b8109-dad-11d1-80b4-00c04fd430c8",
        ] {
            assert_eq!(Uuid::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn version_4_sets_only_its_bits() {
        let uuid = Uuid::v4([0xff; 16]);
        assert_eq!(uuid.version(), 4);
        assert_eq!(uuid.0[6], 0x4f);
        assert_eq!(uuid.0[8], 0xbf);
        let uuid = Uuid::v4([0; 16]);
        assert_eq!(uuid.0[6], 0x40);
        assert_eq!(uuid.0[8], 0x80);
        assert_eq!(uuid.0[0], 0);
    }
}
