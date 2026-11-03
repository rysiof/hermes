//! A window on a stream, after Zephyr's `lib/os/winstream.c`: the writer never waits and never fails, and
//! what's oldest falls off the end. Readers keep a place of their own, and if the stream has run past it,
//! they get what's left, and can tell by how much they fell behind. It's for logs to look at from outside:
//! Zephyr's lets another CPU read with no lock, and here it takes `&mut` to write, so a lock is on the caller.

#[derive(Debug)]
pub struct Winstream<const N: usize> {
    buffer: [u8; N],
    /// How many bytes have ever been written, which also says where the next goes.
    written: u64,
}

/// What a read found.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Read {
    /// Bytes put in the buffer.
    pub length: usize,
    /// Bytes this reader never saw, gone before it looked.
    pub lost: u64,
}

impl<const N: usize> Winstream<N> {
    pub const fn new() -> Self {
        Self {
            buffer: [0; N],
            written: 0,
        }
    }

    /// Adds to the stream, losing what's oldest if there's no room.
    pub fn write(&mut self, data: &[u8]) {
        if N == 0 {
            return;
        }
        self.written += data.len() as u64;
        // Only the last of it can be kept.
        let kept = &data[data.len().saturating_sub(N)..];
        let at = ((self.written - kept.len() as u64) % N as u64) as usize;
        let to_end = (N - at).min(kept.len());
        self.buffer[at..at + to_end].copy_from_slice(&kept[..to_end]);
        self.buffer[..kept.len() - to_end].copy_from_slice(&kept[to_end..]);
    }

    /// How many bytes have ever been written: where a reader that wants only what's new starts.
    pub const fn position(&self) -> u64 {
        self.written
    }

    /// Reads from `position`, a place in the stream from 0, moving it on.
    pub fn read(&self, position: &mut u64, out: &mut [u8]) -> Read {
        let oldest = self.written.saturating_sub(N as u64);
        // A place past the end is one from before a reset, or a mistake. There's nothing to read there.
        if *position > self.written {
            *position = self.written;
        }
        let lost = oldest.saturating_sub(*position);
        *position += lost;
        let available = (self.written - *position) as usize;
        let length = available.min(out.len());
        if length > 0 {
            let at = (*position % N as u64) as usize;
            let to_end = (N - at).min(length);
            out[..to_end].copy_from_slice(&self.buffer[at..at + to_end]);
            out[to_end..length].copy_from_slice(&self.buffer[..length - to_end]);
        }
        *position += length as u64;
        Read { length, lost }
    }
}

impl<const N: usize> Default for Winstream<N> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Rng;
    use std::{vec, vec::Vec};

    #[test]
    fn bigger_than_it_all_keeps_the_end() {
        let mut stream = Winstream::<4>::new();
        stream.write(b"abcdefg");
        let mut at = 0;
        let mut out = [0; 8];
        assert_eq!(stream.read(&mut at, &mut out), Read { length: 4, lost: 3 });
        assert_eq!(&out[..4], b"defg");
        assert_eq!(at, 7);
    }

    #[test]
    fn a_place_past_the_end_reads_nothing() {
        let mut stream = Winstream::<4>::new();
        stream.write(b"ab");
        let mut at = 99;
        assert_eq!(stream.read(&mut at, &mut [0; 4]), Read { length: 0, lost: 0 });
        assert_eq!(at, 2);
    }

    #[test]
    fn nothing_to_keep_it_in() {
        let mut stream = Winstream::<0>::new();
        stream.write(b"ab");
        assert_eq!(stream.position(), 0);
        let mut at = 0;
        assert_eq!(stream.read(&mut at, &mut [0; 4]), Read { length: 0, lost: 0 });
    }

    #[test]
    fn readers_against_the_whole_stream() {
        for seed in 0..30 {
            let mut rng = Rng::new(seed);
            let mut stream = Winstream::<37>::new();
            let mut all: Vec<u8> = Vec::new();
            let mut at = 0u64;
            for _ in 0..3000 {
                if rng.below(2) == 0 {
                    let data: Vec<u8> = (0..rng.below(50)).map(|_| rng.next() as u8).collect();
                    stream.write(&data);
                    all.extend_from_slice(&data);
                } else {
                    let before = at;
                    let mut out = vec![0; rng.below(50) as usize];
                    let read = stream.read(&mut at, &mut out);
                    let start = before + read.lost;
                    assert_eq!(at, start + read.length as u64);
                    assert_eq!(&out[..read.length], &all[start as usize..at as usize]);
                    assert_eq!(start.max(all.len().saturating_sub(37) as u64), start);
                }
            }
        }
    }
}
