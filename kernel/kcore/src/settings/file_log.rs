//! Settings kept in a file: a log of records, each saying a key has a value now or doesn't any more.
//! The last word on a key is what counts. Appending is all a save does, until the file's too long,
//! and it's then rewritten with only what's live.
//!
//! ```text
//! | 0xa7 | key length (u8) | value length (u16, 0xffff if deleted) | key | value | CRC-32 (u32) |
//! ```
//!
//! That a save only ever appends means a torn one only harms itself and what comes after it, and
//! reading stops at the first record that's not right. It's only as safe as the filesystem underneath
//! though, and FAT isn't: losing power can leave a file with the wrong size, or lose its clusters.

use super::{MAX_KEY, SettingsError, check_key, crc32};

const MARK: u8 = 0xa7;
const DELETED: u16 = 0xffff;
const HEADER: usize = 4;
const TRAILER: usize = 4;

/// The most a record can take, for a value of this length.
pub const fn record_size(key: usize, value: usize) -> usize {
    HEADER + key + value + TRAILER
}

/// The longest value that can be represented.
pub const MAX_VALUE: usize = DELETED as usize - 1;

/// Fills in a record, and returns how long it is. `None` for a value says it's deleted.
pub fn encode(key: &str, value: Option<&[u8]>, out: &mut [u8]) -> Result<usize, SettingsError> {
    check_key(key)?;
    let bytes = value.unwrap_or(&[]);
    if bytes.len() > MAX_VALUE {
        return Err(SettingsError::ValueTooLong);
    }
    let size = record_size(key.len(), bytes.len());
    let out = out.get_mut(..size).ok_or(SettingsError::BufferTooSmall(size))?;
    out[0] = MARK;
    out[1] = key.len() as u8;
    let length = value.map_or(DELETED, |bytes| bytes.len() as u16);
    out[2..4].copy_from_slice(&length.to_le_bytes());
    out[HEADER..HEADER + key.len()].copy_from_slice(key.as_bytes());
    out[HEADER + key.len()..size - TRAILER].copy_from_slice(bytes);
    let crc = crc32(&[&out[..size - TRAILER]]);
    out[size - TRAILER..].copy_from_slice(&crc.to_le_bytes());
    Ok(size)
}

/// One record of a log.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Record<'a> {
    pub key: &'a str,
    /// `None` means it's been deleted.
    pub value: Option<&'a [u8]>,
    /// Where it was in the log.
    pub at: usize,
}

/// Goes through a log's records in order, until the first that isn't right. What comes after that is
/// of unknown meaning, as there's no telling where the next record would begin.
pub struct Records<'a> {
    log: &'a [u8],
    at: usize,
    /// It stopped because of something other than the end.
    pub stopped_early: bool,
}

impl<'a> Records<'a> {
    pub fn new(log: &'a [u8]) -> Self {
        Self {
            log,
            at: 0,
            stopped_early: false,
        }
    }

    /// How much of the log is good, which is where appending could safely go on from.
    pub fn good_length(&self) -> usize {
        self.at
    }

    fn parse(&self) -> Option<(Record<'a>, usize)> {
        let rest = &self.log[self.at..];
        let header = rest.get(..HEADER)?;
        if header[0] != MARK || usize::from(header[1]) > MAX_KEY {
            return None;
        }
        let key_length = usize::from(header[1]);
        let raw = u16::from_le_bytes([header[2], header[3]]);
        let value_length = if raw == DELETED { 0 } else { usize::from(raw) };
        let size = record_size(key_length, value_length);
        let record = rest.get(..size)?;
        let stored = u32::from_le_bytes(record[size - TRAILER..].try_into().ok()?);
        if crc32(&[&record[..size - TRAILER]]) != stored {
            return None;
        }
        let key = core::str::from_utf8(&record[HEADER..HEADER + key_length]).ok()?;
        check_key(key).ok()?;
        let value = &record[HEADER + key_length..size - TRAILER];
        Some((
            Record {
                key,
                value: (raw != DELETED).then_some(value),
                at: self.at,
            },
            size,
        ))
    }
}

impl<'a> Iterator for Records<'a> {
    type Item = Record<'a>;

    fn next(&mut self) -> Option<Record<'a>> {
        if self.at >= self.log.len() {
            return None;
        }
        match self.parse() {
            Some((record, size)) => {
                self.at += size;
                Some(record)
            }
            None => {
                self.stopped_early = true;
                None
            }
        }
    }
}

/// Goes through what's live in a log, each key once, with its last value. With a walk per record, as
/// there's nothing else to keep track with, so this isn't for huge logs. Returns whether all of it
/// could be read.
pub fn for_each_live(log: &[u8], mut visit: impl FnMut(&str, &[u8])) -> bool {
    let mut records = Records::new(log);
    while let Some(record) = records.next() {
        let superseded = Records {
            log,
            at: record.at,
            stopped_early: false,
        }
        .skip(1)
        .any(|later| later.key == record.key);
        if !superseded && let Some(value) = record.value {
            visit(record.key, value);
        }
    }
    !records.stopped_early
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Rng;
    use std::collections::BTreeMap;
    use std::string::{String, ToString};
    use std::vec;
    use std::vec::Vec;

    fn append(log: &mut Vec<u8>, key: &str, value: Option<&[u8]>) {
        let mut record = vec![0; 1024];
        let size = encode(key, value, &mut record).unwrap();
        log.extend_from_slice(&record[..size]);
    }

    fn live(log: &[u8]) -> (BTreeMap<String, Vec<u8>>, bool) {
        let mut found = BTreeMap::new();
        let whole = for_each_live(log, |key, value| {
            assert!(found.insert(key.to_string(), value.to_vec()).is_none());
        });
        (found, whole)
    }

    #[test]
    fn the_last_word_on_a_key_counts() {
        let mut log = Vec::new();
        append(&mut log, "a/b", Some(b"one"));
        append(&mut log, "c", Some(b"two"));
        append(&mut log, "a/b", Some(b"three"));
        append(&mut log, "c", None);
        append(&mut log, "d", Some(b""));
        let (found, whole) = live(&log);
        assert!(whole);
        assert_eq!(found.len(), 2);
        assert_eq!(found["a/b"], b"three");
        assert_eq!(found["d"], b"");
    }

    #[test]
    fn encoding_refuses_what_it_cant_represent() {
        let mut out = [0; 16];
        assert_eq!(encode("a//b", Some(b""), &mut out), Err(SettingsError::BadKey));
        assert_eq!(
            encode("abc", Some(&[0; 100]), &mut out),
            Err(SettingsError::BufferTooSmall(111))
        );
        let huge = vec![0; MAX_VALUE + 1];
        assert_eq!(encode("a", Some(&huge), &mut out), Err(SettingsError::ValueTooLong));
    }

    /// A log cut off anywhere has everything before the cut, and nothing made up.
    #[test]
    fn a_log_cut_short_keeps_all_that_came_before() {
        let mut log = Vec::new();
        let mut boundaries = vec![];
        for index in 0..20u8 {
            append(&mut log, &std::format!("k{}", index % 4), Some(&[index; 11]));
            boundaries.push(log.len());
        }
        for cut in 0..log.len() {
            let mut records = Records::new(&log[..cut]);
            let count = records.by_ref().count();
            let expected = boundaries.iter().filter(|b| **b <= cut).count();
            assert_eq!(count, expected, "cut at {}", cut);
            assert_eq!(records.stopped_early, !boundaries.contains(&cut) && cut != 0);
            assert_eq!(
                records.good_length(),
                if expected == 0 { 0 } else { boundaries[expected - 1] }
            );
        }
    }

    #[test]
    fn any_damage_stops_it_there_and_nothing_wrong_comes_out() {
        let mut rng = Rng::new(41);
        for _ in 0..2000 {
            let mut log = Vec::new();
            let mut held: BTreeMap<String, Vec<Vec<u8>>> = BTreeMap::new();
            for index in 0..1 + rng.below(12) {
                let key = std::format!("a/{}", rng.below(4));
                let value = vec![index as u8; rng.below(16) as usize];
                append(&mut log, &key, Some(&value));
                held.entry(key).or_default().push(value);
            }
            let at = rng.below(log.len() as u64) as usize;
            log[at] ^= 1 << rng.below(8);
            for_each_live(&log, |key, value| {
                assert!(held[key].iter().any(|v| v == value), "{} became {:?}", key, value);
            });
        }
    }

    #[test]
    fn noise_never_panics() {
        let mut rng = Rng::new(42);
        for _ in 0..50_000 {
            let mut log: Vec<u8> = (0..rng.below(64)).map(|_| rng.next() as u8).collect();
            if !log.is_empty() {
                log[0] = MARK;
            }
            for_each_live(&log, |_, _| {});
        }
    }

    #[test]
    fn random_logs_match_a_model() {
        let mut rng = Rng::new(43);
        for _ in 0..500 {
            let mut log = Vec::new();
            let mut model = BTreeMap::new();
            for _ in 0..rng.below(40) {
                let key = std::format!("x/{}", rng.below(6));
                if rng.below(4) == 0 {
                    append(&mut log, &key, None);
                    model.remove(&key);
                } else {
                    let value: Vec<u8> = (0..rng.below(20)).map(|_| rng.next() as u8).collect();
                    append(&mut log, &key, Some(&value));
                    model.insert(key, value);
                }
            }
            assert_eq!(live(&log), (model, true));
        }
    }
}
