//! Settings: hierarchical string keys, like `net/ip/addr`, with values of bytes. This is what doesn't
//! depend on where they're kept: what a key may be, which handler it belongs to, and the two forms
//! they're stored in, each of which treats what it reads as hostile.

pub mod file_log;
pub mod nvs_store;
pub mod zms_store;

/// Why a key or a value can't be used, or a setting can't be found.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SettingsError {
    /// Empty, too long, with an empty level or with a character that isn't allowed.
    BadKey,
    /// There's no such setting.
    NotFound,
    /// The value is longer than this can handle.
    ValueTooLong,
    /// The buffer is too small for the value, which is this many bytes.
    BufferTooSmall(usize),
    /// What's stored is damaged.
    Corrupt,
    /// There's no room for it.
    NoSpace,
    /// The storage underneath failed.
    Storage,
    /// A handler refused a value, with this code.
    Handler(i32),
    /// Nothing has been set up to keep settings in.
    NoBackend,
    /// A handler can't call back into settings, as they're busy calling it.
    InHandler,
}

/// The longest a key can be.
pub const MAX_KEY: usize = 64;

/// A key is levels of letters, digits, `_`, `-` and `.`, separated by single slashes. Keeping to these
/// means one can be printed, and stored with no quoting.
pub fn check_key(key: &str) -> Result<(), SettingsError> {
    if key.is_empty() || key.len() > MAX_KEY {
        return Err(SettingsError::BadKey);
    }
    for level in key.split('/') {
        let good = |byte: u8| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.');
        if level.is_empty() || !level.bytes().all(good) {
            return Err(SettingsError::BadKey);
        }
    }
    Ok(())
}

/// What's left of a key below a prefix, or `None` if it isn't below it. It has to end at a level:
/// `net` has `net/ip`, and doesn't have `network`. A key that is the prefix leaves nothing.
pub fn below<'k>(key: &'k str, prefix: &str) -> Option<&'k str> {
    let rest = key.strip_prefix(prefix)?;
    match rest.strip_prefix('/') {
        Some(rest) => Some(rest),
        None if rest.is_empty() => Some(""),
        None => None,
    }
}

/// Of a set of handlers' prefixes, the one a key belongs to: the longest that it's below.
pub fn best_handler<'p>(prefixes: impl Iterator<Item = &'p str>, key: &str) -> Option<&'p str> {
    prefixes
        .filter(|prefix| below(key, prefix).is_some())
        .max_by_key(|prefix| prefix.len())
}

/// CRC-32, of the storage forms.
fn crc32(parts: &[&[u8]]) -> u32 {
    let mut crc = 0xffff_ffff_u32;
    for part in parts {
        for byte in *part {
            crc ^= u32::from(*byte);
            for _ in 0..8 {
                crc = if crc & 1 != 0 { crc >> 1 ^ 0xedb8_8320 } else { crc >> 1 };
            }
        }
    }
    crc
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Rng;
    use std::string::String;

    #[test]
    fn what_a_key_may_be() {
        for good in ["a", "net/ip/addr", "A-b_c.d/0", "a/b/c/d/e/f"] {
            assert_eq!(check_key(good), Ok(()), "{}", good);
        }
        let long = "x".repeat(MAX_KEY);
        assert_eq!(check_key(&long), Ok(()));
        let too_long = "x".repeat(MAX_KEY + 1);
        for bad in ["", "/", "/a", "a/", "a//b", "a b", "a\n", "é", "a/b\0", &too_long] {
            assert_eq!(check_key(bad), Err(SettingsError::BadKey), "{:?}", bad);
        }
    }

    #[test]
    fn what_is_below_what() {
        assert_eq!(below("net/ip/addr", "net"), Some("ip/addr"));
        assert_eq!(below("net/ip/addr", "net/ip"), Some("addr"));
        assert_eq!(below("net", "net"), Some(""));
        assert_eq!(below("network", "net"), None);
        assert_eq!(below("net", "net/ip"), None);
        assert_eq!(below("other", "net"), None);
    }

    #[test]
    fn the_longest_handler_wins() {
        let handlers = ["net", "net/ip", "network", "x"];
        let best = |key| best_handler(handlers.iter().copied(), key);
        assert_eq!(best("net/ip/addr"), Some("net/ip"));
        assert_eq!(best("net/mac"), Some("net"));
        assert_eq!(best("network/a"), Some("network"));
        assert_eq!(best("netw"), None);
        assert_eq!(best("y/z"), None);
    }

    /// Against the obvious way: split them both up, and compare level by level.
    #[test]
    fn random_keys_match_a_model() {
        let mut rng = Rng::new(31);
        let alphabet = ["a", "b", "ab", "/", "/", "-", " "];
        for _ in 0..50_000 {
            let make =
                |rng: &mut Rng| -> String { (0..rng.below(7)).map(|_| alphabet[rng.below(7) as usize]).collect() };
            let key = make(&mut rng);
            let prefix = make(&mut rng);
            let levels: std::vec::Vec<&str> = key.split('/').collect();
            let valid = !key.is_empty() && levels.iter().all(|l| !l.is_empty() && !l.contains(' '));
            assert_eq!(check_key(&key).is_ok(), valid, "{:?}", key);
            if check_key(&key).is_ok() && check_key(&prefix).is_ok() {
                let wanted: std::vec::Vec<&str> = prefix.split('/').collect();
                let is_below = levels.len() >= wanted.len() && levels[..wanted.len()] == wanted[..];
                assert_eq!(below(&key, &prefix).is_some(), is_below, "{:?} {:?}", key, prefix);
            }
        }
    }
}
