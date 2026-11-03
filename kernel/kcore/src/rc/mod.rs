//! What an RC receiver says: sticks and switches as channels, and whether it can still hear the
//! transmitter. Each protocol here is a parser fed a byte at a time from wherever the line comes in,
//! so it doesn't mind how the bytes were split up, and finds its way back after garbage. None of them
//! knows the time. A protocol that has gaps between frames is better off told of one, by `line_idle`,
//! but each also works from the bytes alone.
//!
//! - [`sbus`]: Futaba's, 25 bytes at 100000 baud, 8E2, inverted.
//! - [`crsf`]: TBS Crossfire's, frames with a CRC, at 420000 baud 8N1, both ways.
//! - [`ppm`]: pulses on one wire, from a PWM capture's periods.
//!
//! What the wire is, its rate, parity and whether it's inverted, is for the UART, and nothing here can
//! check it.

pub mod crsf;
pub mod ppm;
pub mod sbus;

/// As many channels as SBUS and CRSF carry in a frame. PPM can carry fewer.
pub const CHANNELS: usize = 16;

/// The middle of a stick, in microseconds of a servo pulse.
pub const CENTER_US: u16 = 1500;

/// What SBUS and CRSF send, 172 to 1811 for 988 to 2012 microseconds, as microseconds of a servo
/// pulse: the scale TBS gives for CRSF, which SBUS receivers use too.
pub const fn ticks_to_us(ticks: u16) -> u16 {
    // (ticks - 992) * 5 / 8 + 1500, rounding to nearest, without going below zero.
    ((ticks as u32 * 5 + 4) / 8 + 880) as u16
}

/// The other way, for what's sent back to a receiver or a simulator.
pub const fn us_to_ticks(us: u16) -> u16 {
    let us = if us < 880 { 880 } else { us };
    (((us - 880) as u32 * 8 + 2) / 5) as u16
}

/// One frame's channels, in microseconds, and how many of them the protocol carried.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Channels {
    us: [u16; CHANNELS],
    count: u8,
}

impl Channels {
    pub const fn new(us: [u16; CHANNELS], count: u8) -> Self {
        Self { us, count }
    }

    /// From raw SBUS or CRSF ticks.
    pub fn from_ticks(ticks: &[u16; CHANNELS]) -> Self {
        let mut us = [0; CHANNELS];
        for (out, tick) in us.iter_mut().zip(ticks) {
            *out = ticks_to_us(*tick);
        }
        Self::new(us, CHANNELS as u8)
    }

    /// Channel `index`, from zero, in microseconds.
    pub fn get(&self, index: usize) -> Option<u16> {
        self.us[..usize::from(self.count)].get(index).copied()
    }

    pub fn len(&self) -> usize {
        usize::from(self.count)
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    pub fn as_slice(&self) -> &[u16] {
        &self.us[..usize::from(self.count)]
    }
}

/// Eleven bits a channel, sixteen of them, the first in the low bits of the first byte: how SBUS and
/// CRSF both pack them, into 22 bytes.
pub fn unpack11(packed: &[u8; 22]) -> [u16; CHANNELS] {
    let mut out = [0; CHANNELS];
    let mut bits: u32 = 0;
    let mut have = 0;
    let mut bytes = packed.iter();
    for channel in &mut out {
        while have < 11 {
            // Sixteen channels are exactly 176 bits, so there's always another byte when one's needed.
            bits |= u32::from(*bytes.next().unwrap_or(&0)) << have;
            have += 8;
        }
        *channel = (bits & 0x7ff) as u16;
        bits >>= 11;
        have -= 11;
    }
    out
}

/// The other way round. Only the low 11 bits of each are kept.
pub fn pack11(channels: &[u16; CHANNELS]) -> [u8; 22] {
    let mut out = [0; 22];
    let mut bits: u32 = 0;
    let mut have = 0;
    let mut at = 0;
    for channel in channels {
        bits |= u32::from(channel & 0x7ff) << have;
        have += 11;
        while have >= 8 {
            out[at] = bits as u8;
            at += 1;
            bits >>= 8;
            have -= 8;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_scale_has_its_ends_and_middle_where_tbs_says() {
        assert_eq!(ticks_to_us(172), 988);
        assert_eq!(ticks_to_us(992), 1500);
        assert_eq!(ticks_to_us(1811), 2012);
        assert_eq!(us_to_ticks(988), 173);
        assert_eq!(us_to_ticks(1500), 992);
        assert_eq!(us_to_ticks(2012), 1811);
        for ticks in 172..=1811 {
            assert!(ticks_to_us(us_to_ticks(ticks_to_us(ticks))) == ticks_to_us(ticks));
        }
        assert_eq!(ticks_to_us(0), 880);
        assert_eq!(us_to_ticks(0), 0);
    }

    #[test]
    fn packing_eleven_bits_goes_both_ways_and_puts_the_first_lowest() {
        let mut channels = [0u16; CHANNELS];
        channels[0] = 0x7ff;
        let packed = pack11(&channels);
        assert_eq!(packed[0], 0xff);
        assert_eq!(packed[1], 0x07);
        assert!(packed[2..].iter().all(|byte| *byte == 0));
        channels = [0; CHANNELS];
        channels[1] = 1;
        assert_eq!(pack11(&channels)[1], 1 << 3);
        for seed in 0..50u32 {
            let mut channels = [0u16; CHANNELS];
            for (index, channel) in channels.iter_mut().enumerate() {
                *channel = ((seed * 977 + index as u32 * 131) % 2048) as u16;
            }
            assert_eq!(unpack11(&pack11(&channels)), channels);
        }
    }

    #[test]
    fn channels_say_only_what_was_carried() {
        let channels = Channels::new([1500; CHANNELS], 8);
        assert_eq!(channels.len(), 8);
        assert_eq!(channels.get(7), Some(1500));
        assert_eq!(channels.get(8), None);
        assert_eq!(channels.as_slice().len(), 8);
    }
}
