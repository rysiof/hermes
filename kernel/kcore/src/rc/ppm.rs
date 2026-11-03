//! PPM: all the channels on one wire, as pulses whose spacing is each channel's value, then a longer gap
//! before the next frame. What a PWM capture measures from edge to edge of the same kind is exactly
//! those spacings, so this takes them one at a time, in microseconds.
//!
//! Nothing in a frame says how many channels it has, so a decoder only believes a count once it's seen
//! it in a few frames in a row, as Betaflight does, which also keeps a frame cut short by a glitch from
//! being taken for a frame of fewer channels.

use super::{CHANNELS, Channels};

/// Limits, after Betaflight's: a channel is 750 to 2250 us, and the gap that ends a frame is at least 2700.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Limits {
    pub min_channel_us: u32,
    pub max_channel_us: u32,
    pub min_sync_us: u32,
    pub min_channels: usize,
    /// Frames in a row with the same count before any is given out.
    pub stable_frames: u32,
}

impl Limits {
    pub const DEFAULT: Self = Self {
        min_channel_us: 750,
        max_channel_us: 2250,
        min_sync_us: 2700,
        min_channels: 4,
        stable_frames: 3,
    };
}

impl Default for Limits {
    fn default() -> Self {
        Self::DEFAULT
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Stats {
    pub frames: u32,
    /// Frames thrown away for a spacing out of range, too few or too many channels, or a count that changed.
    pub refused: u32,
}

pub struct Decoder {
    limits: Limits,
    channels: [u16; CHANNELS],
    count: usize,
    /// None until the first gap, as a decoder can start in the middle of a frame.
    in_frame: bool,
    broken: bool,
    stable_count: usize,
    stable_for: u32,
    stats: Stats,
}

impl Decoder {
    pub const fn new(limits: Limits) -> Self {
        Self {
            limits,
            channels: [0; CHANNELS],
            count: 0,
            in_frame: false,
            broken: false,
            stable_count: 0,
            stable_for: 0,
            stats: Stats { frames: 0, refused: 0 },
        }
    }

    pub fn stats(&self) -> Stats {
        self.stats
    }

    /// The time from one edge to the next of the same kind. Returns a frame when a gap ends one.
    pub fn push(&mut self, interval_us: u32) -> Option<Channels> {
        if interval_us >= self.limits.min_sync_us {
            let frame = self.end_frame();
            self.in_frame = true;
            self.broken = false;
            self.count = 0;
            return frame;
        }
        if !self.in_frame || self.broken {
            return None;
        }
        if !(self.limits.min_channel_us..=self.limits.max_channel_us).contains(&interval_us) || self.count == CHANNELS {
            self.broken = true;
            return None;
        }
        self.channels[self.count] = interval_us as u16;
        self.count += 1;
        None
    }

    fn end_frame(&mut self) -> Option<Channels> {
        if !self.in_frame {
            return None;
        }
        if self.broken || self.count < self.limits.min_channels {
            self.stats.refused += 1;
            self.stable_for = 0;
            return None;
        }
        if self.count != self.stable_count {
            self.stable_count = self.count;
            self.stable_for = 0;
        }
        self.stable_for = self.stable_for.saturating_add(1);
        if self.stable_for < self.limits.stable_frames {
            self.stats.refused += 1;
            return None;
        }
        self.stats.frames += 1;
        Some(Channels::new(self.channels, self.count as u8))
    }

    /// The line's gone quiet: whatever was half done is forgotten, and a count has to be shown again.
    pub fn reset(&mut self) {
        self.in_frame = false;
        self.broken = false;
        self.count = 0;
        self.stable_for = 0;
    }
}

/// The spacings a PPM encoder makes of these channels, for a test or an emulator: each channel, then
/// what's left of `frame_us` as the gap, which has to be long enough to be one.
pub fn encode(channels: &[u16], frame_us: u32, out: &mut [u32]) -> Option<usize> {
    let used: u32 = channels.iter().map(|us| u32::from(*us)).sum();
    let gap = frame_us.checked_sub(used)?;
    if gap < Limits::DEFAULT.min_sync_us || out.len() < channels.len() + 1 {
        return None;
    }
    for (slot, us) in out.iter_mut().zip(channels) {
        *slot = u32::from(*us);
    }
    out[channels.len()] = gap;
    Some(channels.len() + 1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec::Vec;

    const EIGHT: [u16; 8] = [1500, 1000, 2000, 1200, 1800, 1100, 1900, 1500];

    fn stream(frames: usize) -> Vec<u32> {
        let mut out = Vec::new();
        let mut buffer = [0; 17];
        for _ in 0..frames {
            let length = encode(&EIGHT, 22_500, &mut buffer).unwrap();
            out.extend_from_slice(&buffer[..length]);
        }
        out
    }

    fn decode(decoder: &mut Decoder, intervals: &[u32]) -> Vec<Channels> {
        intervals
            .iter()
            .filter_map(|interval| decoder.push(*interval))
            .collect()
    }

    #[test]
    fn frames_come_out_once_the_count_is_known() {
        let mut decoder = Decoder::new(Limits::DEFAULT);
        // The first frame comes before any gap, so it's not seen; then three to settle the count.
        let frames = decode(&mut decoder, &stream(10));
        assert_eq!(frames.len(), 10 - 3);
        for frame in &frames {
            assert_eq!(frame.as_slice(), &EIGHT);
        }
        assert_eq!(decoder.stats().refused, 2);
    }

    #[test]
    fn starting_in_the_middle_of_a_frame_is_no_trouble() {
        let mut decoder = Decoder::new(Limits::DEFAULT);
        let intervals = stream(10);
        let frames = decode(&mut decoder, &intervals[3..]);
        assert_eq!(frames.len(), 10 - 3);
        assert!(frames.iter().all(|frame| frame.as_slice() == EIGHT));
    }

    #[test]
    fn a_glitch_loses_its_frame_and_the_count_has_to_be_shown_again() {
        let mut decoder = Decoder::new(Limits::DEFAULT);
        let mut intervals = stream(6);
        // A spike splits a channel in two in frame 4, which would be ten channels of nonsense.
        let at = 9 * 4 + 2;
        intervals[at] = 300;
        intervals.insert(at + 1, 700);
        intervals.extend(stream(4));
        let frames = decode(&mut decoder, &intervals);
        assert!(frames.iter().all(|frame| frame.as_slice() == EIGHT));
        // Frame 3 counts before it; 4 is lost, 5 and 6 show the count again, and 7, 8 and 9 count.
        assert_eq!(frames.len(), 1 + 3);
    }

    #[test]
    fn a_channel_out_of_range_loses_its_frame_and_only_that() {
        let mut decoder = Decoder::new(Limits::DEFAULT);
        let mut intervals = stream(8);
        // Too long for a channel and too short for a gap, in frame 5, so the count stays as it was.
        intervals[9 * 5 + 3] = 2400;
        let frames = decode(&mut decoder, &intervals);
        assert!(frames.iter().all(|frame| frame.as_slice() == EIGHT));
        // 3 and 4 count; 5 is lost, and 6 and 7 have to show the count again.
        assert_eq!(frames.len(), 2);
        assert_eq!(decoder.stats().refused, 2 + 1 + 2);
    }

    #[test]
    fn too_few_channels_is_no_frame() {
        let mut decoder = Decoder::new(Limits::DEFAULT);
        let mut intervals = Vec::new();
        for _ in 0..10 {
            intervals.extend_from_slice(&[1500, 1500, 1500, 10_000]);
        }
        assert!(decode(&mut decoder, &intervals).is_empty());
    }

    #[test]
    fn more_than_sixteen_is_refused_without_panicking() {
        let mut decoder = Decoder::new(Limits::DEFAULT);
        let mut intervals = Vec::new();
        for _ in 0..5 {
            intervals.extend(core::iter::repeat_n(1000, 20));
            intervals.push(5000);
        }
        assert!(decode(&mut decoder, &intervals).is_empty());
        assert_eq!(decoder.stats().refused, 4);
    }

    #[test]
    fn a_frame_too_full_for_its_gap_cant_be_encoded() {
        let mut buffer = [0; 17];
        assert_eq!(encode(&EIGHT, 12_000, &mut buffer), None);
    }
}
