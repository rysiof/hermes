//! Futaba's SBUS, as receivers send it: every 7 or 14 ms, 25 bytes at 100000 baud, 8E2, with the line
//! inverted, so that a UART needs an inverter in front of it or one of its own.
//!
//! | Byte | What |
//! |---|---|
//! | 0 | `0x0f` |
//! | 1 to 22 | Sixteen channels of 11 bits, the first in the low bits of byte 1 |
//! | 23 | Flags: channel 17 in bit 0, channel 18 in bit 1, a frame lost in bit 2, failsafe in bit 3 |
//! | 24 | `0x00`, or for SBUS2 `0x04`, `0x14`, `0x24` or `0x34`, saying which telemetry slots follow |
//!
//! There's no checksum, so what makes a frame is its first byte, its last, and the four flag bits
//! that are always clear, which rules out most frames found by starting in the wrong place. The real
//! way to find the start is the gap between frames, which `line_idle` is for. Without it, a frame
//! that's refused starts the search again at the next `0x0f` in what's been taken in.
//!
//! "Frame lost" is a receiver saying it missed one from the transmitter and is repeating the last.
//! "Failsafe" is it having missed enough to give up, with the channels at whatever it was set to hold
//! then, which a flight controller mustn't fly on.

use super::{CHANNELS, Channels, unpack11};

pub const FRAME_LEN: usize = 25;
pub const HEADER: u8 = 0x0f;

const FLAG_CH17: u8 = 1 << 0;
const FLAG_CH18: u8 = 1 << 1;
const FLAG_FRAME_LOST: u8 = 1 << 2;
const FLAG_FAILSAFE: u8 = 1 << 3;
const FLAGS_UNUSED: u8 = 0xf0;

/// One frame.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Frame {
    /// As sent, 0 to 2047, with 172 to 1811 the usual range.
    pub ticks: [u16; CHANNELS],
    /// The two channels that are only on or off.
    pub ch17: bool,
    pub ch18: bool,
    pub frame_lost: bool,
    pub failsafe: bool,
}

impl Frame {
    pub fn channels(&self) -> Channels {
        Channels::from_ticks(&self.ticks)
    }

    /// The frame from 25 bytes, if they can be one.
    pub fn decode(bytes: &[u8; FRAME_LEN]) -> Option<Self> {
        let flags = bytes[23];
        if bytes[0] != HEADER || flags & FLAGS_UNUSED != 0 || !footer_ok(bytes[24]) {
            return None;
        }
        let mut packed = [0; 22];
        packed.copy_from_slice(&bytes[1..23]);
        Some(Self {
            ticks: unpack11(&packed),
            ch17: flags & FLAG_CH17 != 0,
            ch18: flags & FLAG_CH18 != 0,
            frame_lost: flags & FLAG_FRAME_LOST != 0,
            failsafe: flags & FLAG_FAILSAFE != 0,
        })
    }

    /// As a receiver would send it, with an SBUS footer.
    pub fn encode(&self) -> [u8; FRAME_LEN] {
        let mut out = [0; FRAME_LEN];
        out[0] = HEADER;
        out[1..23].copy_from_slice(&super::pack11(&self.ticks));
        let flag = |set: bool, bit: u8| if set { bit } else { 0 };
        out[23] = flag(self.ch17, FLAG_CH17)
            | flag(self.ch18, FLAG_CH18)
            | flag(self.frame_lost, FLAG_FRAME_LOST)
            | flag(self.failsafe, FLAG_FAILSAFE);
        out
    }
}

/// SBUS ends with zero; SBUS2's four footers say which slot of telemetry comes next.
fn footer_ok(footer: u8) -> bool {
    footer == 0 || footer & 0x0f == 0x04
}

/// What's been seen, for telling a bad line from a quiet one.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Stats {
    pub frames: u32,
    /// Frames the receiver said it lost, of those.
    pub frames_lost: u32,
    pub failsafes: u32,
    /// Times 25 bytes starting at a header weren't a frame.
    pub refused: u32,
    /// Bytes thrown away looking for a header.
    pub skipped: u32,
}

/// Takes bytes from the line, and makes frames of them.
pub struct Parser {
    buffer: [u8; FRAME_LEN],
    length: usize,
    stats: Stats,
}

impl Default for Parser {
    fn default() -> Self {
        Self::new()
    }
}

impl Parser {
    pub const fn new() -> Self {
        Self {
            buffer: [0; FRAME_LEN],
            length: 0,
            stats: Stats {
                frames: 0,
                frames_lost: 0,
                failsafes: 0,
                refused: 0,
                skipped: 0,
            },
        }
    }

    pub fn stats(&self) -> Stats {
        self.stats
    }

    /// The line's been quiet for longer than a byte takes, so whatever comes next starts a frame.
    pub fn line_idle(&mut self) {
        self.stats.skipped += self.length as u32;
        self.length = 0;
    }

    /// One more byte. Returns a frame if it finished one.
    pub fn push(&mut self, byte: u8) -> Option<Frame> {
        if self.length == 0 && byte != HEADER {
            self.stats.skipped += 1;
            return None;
        }
        self.buffer[self.length] = byte;
        self.length += 1;
        if self.length < FRAME_LEN {
            return None;
        }
        if let Some(frame) = Frame::decode(&self.buffer) {
            self.length = 0;
            self.stats.frames += 1;
            self.stats.frames_lost += u32::from(frame.frame_lost);
            self.stats.failsafes += u32::from(frame.failsafe);
            return Some(frame);
        }
        self.stats.refused += 1;
        // Start again from the next header in what's here, which may be the real start of a frame.
        let next = self.buffer[1..]
            .iter()
            .position(|byte| *byte == HEADER)
            .map(|at| at + 1);
        let from = next.unwrap_or(FRAME_LEN);
        self.stats.skipped += from as u32;
        self.buffer.copy_within(from.., 0);
        self.length = FRAME_LEN - from;
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec::Vec;

    fn sample(seed: u16) -> Frame {
        let mut ticks = [0; CHANNELS];
        for (index, tick) in ticks.iter_mut().enumerate() {
            *tick = 172 + (seed * 37 + index as u16 * 101) % 1640;
        }
        Frame {
            ticks,
            ch17: seed % 2 == 1,
            ch18: seed.is_multiple_of(3),
            frame_lost: false,
            failsafe: false,
        }
    }

    fn feed(parser: &mut Parser, bytes: &[u8]) -> Vec<Frame> {
        bytes.iter().filter_map(|byte| parser.push(*byte)).collect()
    }

    /// A frame worked by hand from the layout: channel 1 at 1024, which is 0x400, its bit 10 landing in
    /// bit 2 of byte 2; channel 2 at 1, in bit 3 of byte 2; failsafe and frame lost both set.
    #[test]
    fn a_frame_worked_by_hand() {
        let mut bytes = [0u8; FRAME_LEN];
        bytes[0] = 0x0f;
        bytes[2] = 0x04 | 0x08;
        bytes[23] = 0x0c;
        let frame = Frame::decode(&bytes).unwrap();
        assert_eq!(frame.ticks[0], 1024);
        assert_eq!(frame.ticks[1], 1);
        assert!(frame.ticks[2..].iter().all(|tick| *tick == 0));
        assert!(frame.failsafe && frame.frame_lost && !frame.ch17 && !frame.ch18);
        assert_eq!(frame.encode(), bytes);
    }

    #[test]
    fn frames_come_out_as_they_went_in_however_the_bytes_are_split() {
        let mut parser = Parser::new();
        let mut stream = Vec::new();
        for seed in 0..20 {
            stream.extend_from_slice(&sample(seed).encode());
        }
        let frames = feed(&mut parser, &stream);
        assert_eq!(frames.len(), 20);
        for (seed, frame) in frames.iter().enumerate() {
            assert_eq!(*frame, sample(seed as u16));
        }
        assert_eq!(parser.stats().refused, 0);
        assert_eq!(parser.stats().skipped, 0);
        assert_eq!(frames[0].channels().get(0), Some(988));
    }

    #[test]
    fn the_flags_are_counted() {
        let mut parser = Parser::new();
        let mut lost = sample(1);
        lost.frame_lost = true;
        let mut failsafe = sample(2);
        failsafe.failsafe = true;
        let frames = feed(&mut parser, &[lost.encode(), failsafe.encode()].concat());
        assert!(frames[0].frame_lost && !frames[0].failsafe);
        assert!(frames[1].failsafe);
        assert_eq!(parser.stats().frames_lost, 1);
        assert_eq!(parser.stats().failsafes, 1);
    }

    #[test]
    fn sbus2_footers_are_frames_and_others_are_not() {
        for footer in [0x04, 0x14, 0x24, 0x34] {
            let mut bytes = sample(3).encode();
            bytes[24] = footer;
            assert!(Frame::decode(&bytes).is_some(), "{footer:#x}");
        }
        for footer in [0x01, 0x0f, 0x40, 0x05, 0xff] {
            let mut bytes = sample(3).encode();
            bytes[24] = footer;
            assert!(Frame::decode(&bytes).is_none(), "{footer:#x}");
        }
        let mut bytes = sample(3).encode();
        bytes[23] |= 0x10;
        assert!(Frame::decode(&bytes).is_none());
    }

    #[test]
    fn garbage_and_a_short_frame_are_got_past() {
        let mut parser = Parser::new();
        let mut stream = std::vec![0x55, 0xaa, 0x00];
        stream.extend_from_slice(&sample(1).encode()[..12]);
        for seed in 2..6 {
            stream.extend_from_slice(&sample(seed).encode());
        }
        let frames = feed(&mut parser, &stream);
        // The short frame swallows the start of the next, and once the search has found its way back, the rest come.
        assert!(frames.len() >= 3, "{}", frames.len());
        assert_eq!(*frames.last().unwrap(), sample(5));
        assert!(frames.iter().all(|frame| (2..6).any(|seed| *frame == sample(seed))));
        assert!(parser.stats().refused >= 1);
    }

    #[test]
    fn a_gap_on_the_line_starts_again() {
        let mut parser = Parser::new();
        let mut stream = Vec::new();
        stream.extend_from_slice(&sample(1).encode()[..12]);
        feed(&mut parser, &stream);
        parser.line_idle();
        let frames = feed(&mut parser, &sample(2).encode());
        assert_eq!(frames, std::vec![sample(2)]);
        assert_eq!(parser.stats().refused, 0);
    }

    #[test]
    fn nonsense_never_panics() {
        let mut parser = Parser::new();
        let mut state = 0x1234_5678u32;
        for _ in 0..100_000 {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            let byte = if state.is_multiple_of(7) { HEADER } else { state as u8 };
            let _ = parser.push(byte);
        }
    }
}
