//! Reading now and deciding what it means later, as Zephyr's `sensor_read` and its decoders: a read
//! copies what the part has, raw, into a buffer behind a `Header` that says when, and a `Decoder`
//! makes values of it, then, later, or somewhere else. A FIFO's worth goes in one buffer, so a part
//! that batches is woken once for many samples, and the bus is busy for as short a time as can be.
//!
//! The buffer is the whole contract between the two halves. Today `Sensor::read` fills it in the
//! caller's thread. An RTIO backend would fill the same buffer from a chain of bus operations it
//! submits, and complete when they have, with nothing about decoding changed. That's where the
//! seam is: `RegisterPart::read_raw` and `newest_at` are what such a backend would call, or do
//! the same as, around its own bus operations.
//!
//! The layout, little-endian:
//!
//! | Bytes | What |
//! |---|---|
//! | 0 | Which part, so that a decoder refuses another's |
//! | 1..4 | The part's settings that its values depend on, such as full scale, its own way |
//! | 4..6 | Samples: the most frames any one channel has |
//! | 6..8 | How many bytes of the part's own follow the header |
//! | 8..16 | When the newest sample was taken, in nanoseconds of uptime |
//! | 16..20 | Nanoseconds between samples |
//! | 20..24 | Nothing yet |

use super::{Channel, SensorError, SensorValue};

pub const HEADER_LEN: usize = 24;

/// Parts' numbers for `Header::part`.
pub const PART_LIS3DH: u8 = 1;
pub const PART_LSM6DSO: u8 = 2;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Header {
    pub part: u8,
    pub config: [u8; 3],
    pub samples: u16,
    pub length: u16,
    pub timestamp_ns: u64,
    pub period_ns: u32,
}

impl Header {
    pub fn write(&self, out: &mut [u8]) -> Result<(), SensorError> {
        let out = out.get_mut(..HEADER_LEN).ok_or(SensorError::NoSpace)?;
        out[0] = self.part;
        out[1..4].copy_from_slice(&self.config);
        out[4..6].copy_from_slice(&self.samples.to_le_bytes());
        out[6..8].copy_from_slice(&self.length.to_le_bytes());
        out[8..16].copy_from_slice(&self.timestamp_ns.to_le_bytes());
        out[16..20].copy_from_slice(&self.period_ns.to_le_bytes());
        out[20..24].fill(0);
        Ok(())
    }

    /// The header, and the part's own bytes after it. Refuses a buffer that's too short for what
    /// it says it holds, which is a read cut short or something that isn't one.
    pub fn parse(buffer: &[u8]) -> Result<(Self, &[u8]), SensorError> {
        let header = buffer.get(..HEADER_LEN).ok_or(SensorError::InvalidValue)?;
        let u16_at = |at: usize| u16::from_le_bytes([header[at], header[at + 1]]);
        let mut timestamp = [0; 8];
        timestamp.copy_from_slice(&header[8..16]);
        let parsed = Self {
            part: header[0],
            config: [header[1], header[2], header[3]],
            samples: u16_at(4),
            length: u16_at(6),
            timestamp_ns: u64::from_le_bytes(timestamp),
            period_ns: u32::from_le_bytes([header[16], header[17], header[18], header[19]]),
        };
        let body = buffer
            .get(HEADER_LEN..HEADER_LEN + usize::from(parsed.length))
            .ok_or(SensorError::InvalidValue)?;
        Ok((parsed, body))
    }

    /// When the sample at `index`, of `count` of one channel, was taken: the newest is last, and
    /// the rest a period apart before it.
    pub fn timestamp_of(&self, index: usize, count: usize) -> u64 {
        let back = count.saturating_sub(index + 1) as u64;
        self.timestamp_ns.saturating_sub(back * u64::from(self.period_ns))
    }
}

/// One sample of a channel. A channel of three axes has all three; one of one has it first.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Frame {
    pub timestamp_ns: u64,
    pub values: [SensorValue; 3],
}

/// Makes values of what a part's `read` gave. Each part has one, in a static.
pub trait Decoder: Sync {
    /// How many frames of `channel` the buffer has.
    fn frame_count(&self, buffer: &[u8], channel: Channel) -> Result<usize, SensorError>;
    /// Decodes frames of `channel` from `*cursor` on into `out`, as many as fit, moves `cursor` past
    /// them, and says how many. Zero means there are none left.
    fn decode(
        &self,
        buffer: &[u8],
        channel: Channel,
        cursor: &mut usize,
        out: &mut [Frame],
    ) -> Result<usize, SensorError>;
}

/// When the newest of `samples` was taken, for a header.
///
/// If an interrupt was taken since the last read, it came when the FIFO reached `watermark`, or for
/// one that isn't batching, when the sample came, which is a watermark of one. What's come since
/// came a period apart, so the newest is that many periods after the interrupt. With no interrupt
/// to go by, the newest is as of now. Either way it's no better than the clock that timed it.
pub fn newest_at(interrupt_ns: Option<u64>, now_ns: u64, samples: u16, watermark: u16, period_ns: u32) -> u64 {
    match interrupt_ns {
        Some(at) => {
            let since = u64::from(samples.saturating_sub(watermark.max(1)));
            at + since * u64::from(period_ns)
        }
        None => now_ns,
    }
}

/// Fills `buffer` from a part: its raw bytes behind a header with the time in it. What a driver's
/// `Sensor::read` is, and what an RTIO backend would do around bus operations of its own.
pub fn encode(
    part: &mut dyn super::transport::RegisterPart,
    regs: &dyn super::transport::Transport,
    buffer: &mut [u8],
    interrupt_ns: Option<u64>,
    now_ns: u64,
) -> Result<usize, SensorError> {
    let body = buffer.get_mut(HEADER_LEN..).ok_or(SensorError::NoSpace)?;
    let mut header = part.read_raw(regs, body)?;
    header.timestamp_ns = newest_at(interrupt_ns, now_ns, header.samples, part.watermark(), header.period_ns);
    header.write(buffer)?;
    Ok(HEADER_LEN + usize::from(header.length))
}

/// All of a channel's frames, through a decoder, a few at a time, for what wants to go through them
/// in order without a buffer of its own.
pub fn for_each_frame(
    decoder: &dyn Decoder,
    buffer: &[u8],
    channel: Channel,
    mut f: impl FnMut(Frame),
) -> Result<usize, SensorError> {
    let mut cursor = 0;
    let mut total = 0;
    let mut frames = [Frame::default(); 8];
    loop {
        let count = decoder.decode(buffer, channel, &mut cursor, &mut frames)?;
        if count == 0 {
            return Ok(total);
        }
        frames[..count].iter().for_each(|frame| f(*frame));
        total += count;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_header_comes_back_as_it_went() {
        let header = Header {
            part: PART_LSM6DSO,
            config: [1, 2, 3],
            samples: 300,
            length: 4,
            timestamp_ns: 0x0123_4567_89ab_cdef,
            period_ns: 9_615_384,
        };
        let mut buffer = [0xaa; HEADER_LEN + 4];
        header.write(&mut buffer).unwrap();
        let (back, body) = Header::parse(&buffer).unwrap();
        assert_eq!(back, header);
        assert_eq!(body, [0xaa; 4]);
        // Cut short, it isn't believed.
        assert_eq!(Header::parse(&buffer[..HEADER_LEN + 3]), Err(SensorError::InvalidValue));
        assert_eq!(header.write(&mut [0; HEADER_LEN - 1]), Err(SensorError::NoSpace));
    }

    #[test]
    fn samples_are_a_period_apart_ending_at_the_newest() {
        let header = Header {
            timestamp_ns: 1_000_000,
            period_ns: 1000,
            ..Header::default()
        };
        assert_eq!(header.timestamp_of(4, 5), 1_000_000);
        assert_eq!(header.timestamp_of(0, 5), 996_000);
        assert_eq!(header.timestamp_of(0, 1), 1_000_000);
    }

    #[test]
    fn the_newest_is_after_the_interrupt_by_what_came_past_the_watermark() {
        // Interrupted at 8 of them, and 11 by the time they're read.
        assert_eq!(newest_at(Some(5000), 9000, 11, 8, 100), 5300);
        // Exactly the watermark: it's the interrupt's time.
        assert_eq!(newest_at(Some(5000), 9000, 8, 8, 100), 5000);
        // Not batching, as a watermark of one, or none said.
        assert_eq!(newest_at(Some(5000), 9000, 1, 1, 100), 5000);
        assert_eq!(newest_at(Some(5000), 9000, 3, 0, 100), 5200);
        // Nothing to go by.
        assert_eq!(newest_at(None, 9000, 11, 8, 100), 9000);
    }
}
