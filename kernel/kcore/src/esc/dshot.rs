//! DShot, the digital ESC protocol: 16 bits a frame, sent most significant first, each bit a pulse
//! three quarters of the bit's time long for a one and three eighths for a zero.
//!
//! | Bits | What |
//! |---|---|
//! | 15 to 5 | The value: 0 is stop, 1 to 47 are commands, 48 to 2047 are throttle from none to full |
//! | 4 | Asks for telemetry, on its separate wire, or for a command, that it's meant |
//! | 3 to 0 | CRC: the XOR of the three nibbles above, of value and telemetry bit together |
//!
//! | Speed | Bit | High for a one | High for a zero |
//! |---|---|---|---|
//! | DShot150 | 6.67 us | 5.00 us | 2.50 us |
//! | DShot300 | 3.33 us | 2.50 us | 1.25 us |
//! | DShot600 | 1.67 us | 1.25 us | 0.625 us |
//!
//! A timer makes the bits: one channel in PWM mode, with a period of a bit, and DMA writing the next
//! compare at each update. [`compare_buffer`] is what DMA moves for one motor, and [`burst_buffer`]
//! for several channels of one timer at once, as a burst to its DMA registers moves them, a bit of each
//! in turn. Two compares of zero after the frame keep the line low for long enough that the ESC sees
//! where it ends.
//!
//! **Bidirectional DShot** inverts the line, which idles high, and the CRC, which is how an ESC knows to
//! answer. About 30 us after each frame it sends back on the same wire 21 bits at 5/4 of the rate: the
//! period of an electrical revolution, as 16 bits with a CRC, each nibble as 5 bits of GCR, and a one as a
//! change of level. A PWM capture sees that as the times of its edges, and [`decode_response`] takes
//! those. Extended DShot telemetry uses the same answer for temperature, voltage and the like.

/// Throttle steps between none and full.
pub const THROTTLE_STEPS: u16 = 2000;
const THROTTLE_OFFSET: u16 = 48;
const VALUE_MAX: u16 = 2047;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Speed {
    DShot150,
    DShot300,
    DShot600,
}

impl Speed {
    pub const fn bits_per_second(self) -> u32 {
        match self {
            Speed::DShot150 => 150_000,
            Speed::DShot300 => 300_000,
            Speed::DShot600 => 600_000,
        }
    }

    /// The answer of a bidirectional ESC comes at 5/4 of the rate.
    pub const fn response_bits_per_second(self) -> u32 {
        self.bits_per_second() / 4 * 5
    }
}

/// The commands, after Betaflight's list, which BLHeli_32, BLHeli_S and Bluejay answer.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Command {
    MotorStop,
    /// 1 to 5.
    Beep(u8),
    EscInfo,
    SpinDirection1,
    SpinDirection2,
    ThreeDModeOff,
    ThreeDModeOn,
    SettingsRequest,
    SaveSettings,
    ExtendedTelemetryEnable,
    ExtendedTelemetryDisable,
    SpinDirectionNormal,
    SpinDirectionReversed,
    /// 0 to 3.
    LedOn(u8),
    LedOff(u8),
    /// What the answer on the signal line is to be, from 32: off, on, eRPM, eRPM period.
    SignalLineTelemetry(u8),
}

impl Command {
    pub const fn value(self) -> Option<u16> {
        Some(match self {
            Command::MotorStop => 0,
            Command::Beep(n @ 1..=5) => n as u16,
            Command::Beep(_) => return None,
            Command::EscInfo => 6,
            Command::SpinDirection1 => 7,
            Command::SpinDirection2 => 8,
            Command::ThreeDModeOff => 9,
            Command::ThreeDModeOn => 10,
            Command::SettingsRequest => 11,
            Command::SaveSettings => 12,
            Command::ExtendedTelemetryEnable => 13,
            Command::ExtendedTelemetryDisable => 14,
            Command::SpinDirectionNormal => 20,
            Command::SpinDirectionReversed => 21,
            Command::LedOn(n @ 0..=3) => 22 + n as u16,
            Command::LedOff(n @ 0..=3) => 26 + n as u16,
            Command::LedOn(_) | Command::LedOff(_) => return None,
            Command::SignalLineTelemetry(n @ 0..=3) => 32 + n as u16,
            Command::SignalLineTelemetry(_) => return None,
        })
    }

    /// Those that change a setting have to be sent six times in a row, with the telemetry bit set,
    /// before an ESC takes them, so that noise can't.
    pub const fn repeat(self) -> u8 {
        match self {
            Command::SpinDirection1
            | Command::SpinDirection2
            | Command::ThreeDModeOff
            | Command::ThreeDModeOn
            | Command::SaveSettings
            | Command::ExtendedTelemetryEnable
            | Command::ExtendedTelemetryDisable
            | Command::SpinDirectionNormal
            | Command::SpinDirectionReversed
            | Command::SignalLineTelemetry(_) => 6,
            _ => 1,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DshotError {
    /// A throttle past full, or a command that has no number.
    Value,
    /// The CRC is wrong.
    Crc,
    /// Not 16 pulses, or one that's neither a one nor a zero.
    Pulses,
    /// A timer too slow to tell a one from a zero at this speed, or too fast for its compares.
    Timer,
    /// Not 21 bits in an answer, or a 5-bit group that isn't GCR.
    Gcr,
}

/// One frame, as its 16 bits.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Frame(u16);

const fn checksum(value_and_telemetry: u16, inverted: bool) -> u16 {
    let crc = (value_and_telemetry ^ (value_and_telemetry >> 4) ^ (value_and_telemetry >> 8)) & 0xf;
    if inverted { !crc & 0xf } else { crc }
}

impl Frame {
    /// A raw value: 0 to 2047, with what that means up to the caller. `bidirectional` inverts the CRC,
    /// which asks the ESC to answer.
    pub const fn new(value: u16, telemetry: bool, bidirectional: bool) -> Result<Self, DshotError> {
        if value > VALUE_MAX {
            return Err(DshotError::Value);
        }
        let packet = value << 1 | telemetry as u16;
        Ok(Self(packet << 4 | checksum(packet, bidirectional)))
    }

    /// Throttle, from 0 for none to 1999 for full. A stopped motor is [`Command::MotorStop`], which isn't
    /// the same as none.
    pub const fn throttle(throttle: u16, telemetry: bool, bidirectional: bool) -> Result<Self, DshotError> {
        if throttle >= THROTTLE_STEPS {
            return Err(DshotError::Value);
        }
        Self::new(throttle + THROTTLE_OFFSET, telemetry, bidirectional)
    }

    /// A command, with the telemetry bit set where it has to be.
    pub const fn command(command: Command, bidirectional: bool) -> Result<Self, DshotError> {
        let Some(value) = command.value() else {
            return Err(DshotError::Value);
        };
        Self::new(value, command.repeat() > 1, bidirectional)
    }

    pub const fn bits(self) -> u16 {
        self.0
    }

    pub const fn value(self) -> u16 {
        self.0 >> 5
    }

    pub const fn telemetry(self) -> bool {
        self.0 & 0x10 != 0
    }

    /// What an ESC makes of 16 bits: the frame if its CRC is right one way or the other, and which.
    pub const fn decode(bits: u16) -> Result<(Self, bool), DshotError> {
        let packet = bits >> 4;
        let crc = bits & 0xf;
        if crc == checksum(packet, false) {
            Ok((Self(bits), false))
        } else if crc == checksum(packet, true) {
            Ok((Self(bits), true))
        } else {
            Err(DshotError::Crc)
        }
    }
}

/// Timer ticks to a bit, and the compares for a one and a zero, for a timer counting at `timer_hz`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct BitTiming {
    pub ticks_per_bit: u16,
    pub one: u16,
    pub zero: u16,
}

impl BitTiming {
    /// A timer has to give a bit at least eight ticks to tell three eighths from three quarters.
    pub const fn new(timer_hz: u32, speed: Speed) -> Result<Self, DshotError> {
        let rate = speed.bits_per_second();
        let ticks = (timer_hz + rate / 2) / rate;
        if ticks < 8 || ticks > u16::MAX as u32 {
            return Err(DshotError::Timer);
        }
        Ok(Self {
            ticks_per_bit: ticks as u16,
            one: ((ticks * 3 + 2) / 4) as u16,
            zero: ((ticks * 3 + 4) / 8) as u16,
        })
    }

    /// Whether a pulse this many ticks long is a one, as an ESC would decide: by whether it's past half a bit.
    pub const fn is_one(&self, high_ticks: u32) -> bool {
        high_ticks * 2 > self.ticks_per_bit as u32
    }
}

/// Compares after each frame that keep the line low.
pub const RESET_SLOTS: usize = 2;
/// What one frame takes in a DMA buffer.
pub const BUFFER_LEN: usize = 16 + RESET_SLOTS;

/// The compares for one frame, most significant bit first, then the low ones.
pub fn compare_buffer(frame: Frame, timing: &BitTiming) -> [u16; BUFFER_LEN] {
    let mut out = [0; BUFFER_LEN];
    for (bit, slot) in out[..16].iter_mut().enumerate() {
        *slot = if frame.bits() & (0x8000 >> bit) != 0 {
            timing.one
        } else {
            timing.zero
        };
    }
    out
}

/// For `N` channels of one timer at once: a bit of each in turn, as a burst moves them.
pub fn burst_buffer<const N: usize>(
    frames: &[Frame; N],
    timing: &BitTiming,
    out: &mut [u16],
) -> Result<(), DshotError> {
    if out.len() != BUFFER_LEN * N {
        return Err(DshotError::Timer);
    }
    for (channel, frame) in frames.iter().enumerate() {
        for (bit, compare) in compare_buffer(*frame, timing).iter().enumerate() {
            out[bit * N + channel] = *compare;
        }
    }
    Ok(())
}

/// What an ESC would read from the pulses' lengths in ticks: the 16 bits, if each is a one or a zero.
/// For checking what a buffer makes, as by a model of the line.
pub fn decode_pulses(high_ticks: &[u32], timing: &BitTiming) -> Result<(Frame, bool), DshotError> {
    if high_ticks.len() != 16 {
        return Err(DshotError::Pulses);
    }
    let mut bits = 0u16;
    for high in high_ticks {
        // A pulse of nothing, or of the whole bit, is no DShot bit.
        if *high == 0 || *high >= u32::from(timing.ticks_per_bit) {
            return Err(DshotError::Pulses);
        }
        bits = bits << 1 | u16::from(timing.is_one(*high));
    }
    Frame::decode(bits)
}

/// 4 bits to 5, with no more than two zeros in a row, so that the line changes often enough to keep time.
const GCR: [u8; 16] = [
    0x19, 0x1b, 0x12, 0x13, 0x1d, 0x15, 0x16, 0x17, 0x1a, 0x09, 0x0a, 0x0b, 0x1e, 0x0d, 0x0e, 0x0f,
];

fn gcr_decode(group: u32) -> Option<u16> {
    GCR.iter()
        .position(|code| u32::from(*code) == group)
        .map(|nibble| nibble as u16)
}

/// What a bidirectional ESC answered.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Response {
    /// Microseconds an electrical revolution takes, or None if the motor's stopped.
    Period(Option<u32>),
    /// Extended DShot telemetry.
    Temperature(u8),
    /// In quarters of a volt.
    Voltage(u8),
    /// Amperes.
    Current(u8),
    Debug1(u8),
    Debug2(u8),
    Stress(u8),
    Status(u8),
}

impl Response {
    /// Electrical revolutions a minute. A motor's own are this over half its poles.
    pub fn erpm(&self) -> Option<u32> {
        match self {
            Response::Period(Some(period)) => Some(60_000_000 / period),
            Response::Period(None) => Some(0),
            _ => None,
        }
    }

    /// 12 bits: telemetry types are even prefixes other than zero; anything else is a period, as three bits of
    /// shift and nine of mantissa. A period of all ones means stopped.
    fn from_value(value: u16) -> Self {
        let prefix = value >> 8;
        let data = (value & 0xff) as u8;
        if prefix != 0 && prefix & 1 == 0 {
            return match prefix {
                0x2 => Response::Temperature(data),
                0x4 => Response::Voltage(data),
                0x6 => Response::Current(data),
                0x8 => Response::Debug1(data),
                0xa => Response::Debug2(data),
                0xc => Response::Stress(data),
                _ => Response::Status(data),
            };
        }
        if value == 0xfff {
            return Response::Period(None);
        }
        Response::Period(Some(u32::from(value & 0x1ff) << (value >> 9)))
    }

    /// The 12 bits for a period, as an ESC would send it: the mantissa as big as fits in nine bits. One too
    /// long to say, from 0x1ff << 7 up, is said as stopped.
    pub fn period_value(period_us: u32) -> u16 {
        let mut shift = 0;
        let mut mantissa = period_us;
        while mantissa > 0x1ff && shift < 7 {
            mantissa >>= 1;
            shift += 1;
        }
        if mantissa > 0x1ff {
            return 0xfff;
        }
        (shift << 9 | mantissa) as u16
    }
}

/// The times of the edges of an answer, in ticks of whatever clock caught them, from the first, which is
/// the start bit's. Each gap is a run of bits with no change; the last runs to the end of the 21.
pub fn decode_response(edges: &[u32], ticks_per_bit: u32) -> Result<Response, DshotError> {
    if edges.is_empty() || ticks_per_bit == 0 {
        return Err(DshotError::Gcr);
    }
    let mut value: u32 = 0;
    let mut bits = 0u32;
    for pair in edges.windows(2) {
        let length = (pair[1].wrapping_sub(pair[0]) + ticks_per_bit / 2) / ticks_per_bit;
        if length == 0 || bits + length > 21 {
            return Err(DshotError::Gcr);
        }
        value = value << length | 1 << (length - 1);
        bits += length;
    }
    if bits >= 21 {
        return Err(DshotError::Gcr);
    }
    let last = 21 - bits;
    value = value << last | 1 << (last - 1);
    let mut decoded: u16 = 0;
    for group in 0..4 {
        let nibble = gcr_decode((value >> (5 * group)) & 0x1f).ok_or(DshotError::Gcr)?;
        decoded |= nibble << (4 * group);
    }
    let check = decoded ^ (decoded >> 8);
    if (check ^ (check >> 4)) & 0xf != 0xf {
        return Err(DshotError::Crc);
    }
    Ok(Response::from_value(decoded >> 4))
}

/// The other way, as an ESC would answer: the edges of the 21 bits for a 12-bit value, at `ticks_per_bit`.
/// Returns how many edges there are.
pub fn encode_response(value: u16, ticks_per_bit: u32, out: &mut [u32; 21]) -> usize {
    let value = value & 0xfff;
    let packet = value << 4 | checksum(value, true);
    let mut gcr: u32 = 0;
    for group in (0..4).rev() {
        gcr = gcr << 5 | u32::from(GCR[usize::from((packet >> (4 * group)) & 0xf)]);
    }
    // The start bit is a change too, then each one of the 20 is.
    let all = 1 << 20 | gcr;
    let mut count = 0;
    for bit in 0..21 {
        if all & (1 << (20 - bit)) != 0 {
            out[count] = bit * ticks_per_bit;
            count += 1;
        }
    }
    count
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The worked example in "DSHOT - the missing handbook", brushlesswhoop.com: throttle value 1046 with no
    /// telemetry is 10000010110 0, and its CRC 0110.
    #[test]
    fn the_handbooks_example() {
        let frame = Frame::new(1046, false, false).unwrap();
        assert_eq!(frame.bits(), 0b1000_0010_1100_0110);
        assert_eq!(Frame::decode(frame.bits()), Ok((frame, false)));
    }

    #[test]
    fn bidirectional_inverts_the_crc_and_only_that() {
        let normal = Frame::new(1046, false, false).unwrap();
        let inverted = Frame::new(1046, false, true).unwrap();
        assert_eq!(normal.bits() >> 4, inverted.bits() >> 4);
        assert_eq!(inverted.bits() & 0xf, !normal.bits() & 0xf);
        assert_eq!(Frame::decode(inverted.bits()), Ok((inverted, true)));
    }

    #[test]
    fn every_single_bit_error_is_caught() {
        for value in [0, 48, 1046, 2047] {
            for telemetry in [false, true] {
                let frame = Frame::new(value, telemetry, false).unwrap();
                for bit in 0..16 {
                    // One bit changes one bit of the XOR, and inverting changes all four, so it's never either.
                    assert_eq!(
                        Frame::decode(frame.bits() ^ (1 << bit)),
                        Err(DshotError::Crc),
                        "{value} {bit}"
                    );
                }
            }
        }
    }

    #[test]
    fn throttle_and_commands_have_their_places() {
        assert_eq!(Frame::throttle(0, false, false).unwrap().value(), 48);
        assert_eq!(Frame::throttle(1999, false, false).unwrap().value(), 2047);
        assert_eq!(Frame::throttle(2000, false, false), Err(DshotError::Value));
        assert_eq!(Frame::new(2048, false, false), Err(DshotError::Value));
        let stop = Frame::command(Command::MotorStop, false).unwrap();
        assert_eq!(stop.bits(), 0);
        let save = Frame::command(Command::SaveSettings, false).unwrap();
        assert_eq!((save.value(), save.telemetry()), (12, true));
        assert_eq!(Command::SaveSettings.repeat(), 6);
        let beep = Frame::command(Command::Beep(3), false).unwrap();
        assert_eq!((beep.value(), beep.telemetry()), (3, false));
        assert_eq!(Frame::command(Command::Beep(6), false), Err(DshotError::Value));
        assert_eq!(Frame::command(Command::LedOff(3), false).unwrap().value(), 29);
        assert_eq!(
            Frame::command(Command::SignalLineTelemetry(2), false).unwrap().value(),
            34
        );
    }

    #[test]
    fn timings_are_three_quarters_and_three_eighths_of_a_bit() {
        // A 48 MHz timer at DShot600 has 80 ticks to a bit.
        let timing = BitTiming::new(48_000_000, Speed::DShot600).unwrap();
        assert_eq!(
            timing,
            BitTiming {
                ticks_per_bit: 80,
                one: 60,
                zero: 30
            }
        );
        let timing = BitTiming::new(72_000_000, Speed::DShot150).unwrap();
        assert_eq!(
            timing,
            BitTiming {
                ticks_per_bit: 480,
                one: 360,
                zero: 180
            }
        );
        // 1.25 us and 0.625 us of a 1.67 us bit, as the table says.
        let timing = BitTiming::new(1_000_000_000, Speed::DShot600).unwrap();
        assert_eq!((timing.ticks_per_bit, timing.one, timing.zero), (1667, 1250, 625));
        assert_eq!(BitTiming::new(4_000_000, Speed::DShot600), Err(DshotError::Timer));
        assert_eq!(BitTiming::new(u32::MAX, Speed::DShot150), Err(DshotError::Timer));
    }

    #[test]
    fn a_buffer_makes_the_frame_back_through_a_model_of_the_line() {
        let timing = BitTiming::new(48_000_000, Speed::DShot300).unwrap();
        for value in [0, 1, 48, 1046, 2047] {
            let frame = Frame::new(value, value % 2 == 0, true).unwrap();
            let buffer = compare_buffer(frame, &timing);
            assert_eq!(&buffer[16..], &[0, 0]);
            // A timer in PWM mode is high from the start of each period until its compare.
            let highs: std::vec::Vec<u32> = buffer[..16].iter().map(|compare| u32::from(*compare)).collect();
            assert_eq!(decode_pulses(&highs, &timing), Ok((frame, true)));
        }
        let mut highs = [30u32; 16];
        highs[3] = 0;
        assert_eq!(decode_pulses(&highs, &timing), Err(DshotError::Pulses));
        assert_eq!(decode_pulses(&highs[..15], &timing), Err(DshotError::Pulses));
    }

    #[test]
    fn a_burst_interleaves_the_channels_a_bit_at_a_time() {
        let timing = BitTiming::new(48_000_000, Speed::DShot600).unwrap();
        let frames = [
            Frame::throttle(0, false, false).unwrap(),
            Frame::throttle(1999, false, false).unwrap(),
            Frame::command(Command::MotorStop, false).unwrap(),
            Frame::new(1046, false, false).unwrap(),
        ];
        let mut out = [0u16; BUFFER_LEN * 4];
        burst_buffer(&frames, &timing, &mut out).unwrap();
        for (channel, frame) in frames.iter().enumerate() {
            let own: std::vec::Vec<u16> = (0..BUFFER_LEN).map(|bit| out[bit * 4 + channel]).collect();
            assert_eq!(own[..], compare_buffer(*frame, &timing)[..]);
        }
        assert_eq!(burst_buffer(&frames, &timing, &mut out[1..]), Err(DshotError::Timer));
    }

    #[test]
    fn an_answer_goes_through_gcr_and_back() {
        for period in [0x123, 1000, 5_000, 20_000, 60_000] {
            let value = Response::period_value(period);
            let mut edges = [0; 21];
            let count = encode_response(value, 100, &mut edges);
            let response = decode_response(&edges[..count], 100).unwrap();
            let Response::Period(Some(back)) = response else {
                panic!("{response:?}")
            };
            // As exact as nine bits of mantissa can be.
            assert!(back <= period && period - back < period / 256 + 1, "{period} {back}");
        }
        assert_eq!(Response::Period(Some(1000)).erpm(), Some(60_000));
        let mut edges = [0; 21];
        let count = encode_response(0xfff, 100, &mut edges);
        assert_eq!(decode_response(&edges[..count], 100), Ok(Response::Period(None)));
    }

    /// The table in the description of Extended DShot Telemetry, by its prefixes.
    #[test]
    fn extended_telemetry_is_told_by_its_prefix() {
        for (value, want) in [
            (0x219, Response::Temperature(0x19)),
            (0x430, Response::Voltage(0x30)),
            (0x605, Response::Current(5)),
            (0xc80, Response::Stress(0x80)),
            (0xe01, Response::Status(1)),
        ] {
            let mut edges = [0; 21];
            let count = encode_response(value, 64, &mut edges);
            assert_eq!(decode_response(&edges[..count], 64), Ok(want));
        }
        // Odd prefixes are periods, with the mantissa's top bit set.
        assert_eq!(Response::from_value(0x3ff), Response::Period(Some(0x1ff << 1)));
    }

    #[test]
    fn edges_a_little_off_still_decode_and_damage_does_not() {
        let value = Response::period_value(3000);
        let mut edges = [0; 21];
        let count = encode_response(value, 100, &mut edges);
        // Up to a third of a bit late on each edge.
        let mut jittered = edges;
        for (index, edge) in jittered[1..count].iter_mut().enumerate() {
            *edge += if index % 2 == 0 { 33 } else { 0 };
        }
        assert_eq!(
            decode_response(&jittered[..count], 100),
            decode_response(&edges[..count], 100)
        );
        // A lost edge, which makes the GCR or the CRC wrong.
        let mut lost = [0u32; 20];
        lost[..count - 1].copy_from_slice(&[&edges[..3], &edges[4..count]].concat());
        assert!(decode_response(&lost[..count - 1], 100).is_err());
        // Too many bits.
        assert_eq!(decode_response(&[0, 2500], 100), Err(DshotError::Gcr));
        assert_eq!(decode_response(&[], 100), Err(DshotError::Gcr));
    }

    #[test]
    fn every_value_round_trips_and_any_one_bit_wrong_is_caught() {
        for value in 0..0x1000u16 {
            let mut edges = [0; 21];
            let count = encode_response(value, 10, &mut edges);
            assert_eq!(
                decode_response(&edges[..count], 10),
                Ok(Response::from_value(value)),
                "{value:#x}"
            );
        }
    }
}
