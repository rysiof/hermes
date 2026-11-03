//! ST's LSM6DSO, an accelerometer and gyroscope in one, from its datasheet (DS12140) and as Zephyr's
//! `lsm6dso` drives it: on I2C or SPI, with its interrupt line for new data and for its FIFO, which
//! batches both sensors' samples as tagged words. **This has only ever run against `Emul`**, so it's
//! *model*.
//!
//! Left out: its own timestamps in the FIFO, the temperature in it, and its motion, tap and tilt
//! engines. Times come from when its interrupt came, as `read::newest_at` says.
//!
//! Where the emulator chooses what the datasheet leaves open: a FIFO word goes once its last byte,
//! `FIFO_DATA_OUT_Z_H`, has been read; "full" is when every word it has is in use; and it has 64 words,
//! which is far fewer than the part.

use super::emul::RegisterModel;
use super::read::{Decoder, Frame, Header, PART_LSM6DSO};
use super::transport::{RegisterPart, Style, Transport};
use super::trigger::{TriggerKind, TriggerSet};
use super::{Attribute, Channel, SensorError, SensorValue};

const FIFO_CTRL1: u8 = 0x07;
const FIFO_CTRL2: u8 = 0x08;
const FIFO_CTRL3: u8 = 0x09;
const FIFO_CTRL4: u8 = 0x0a;
const INT1_CTRL: u8 = 0x0d;
const WHO_AM_I: u8 = 0x0f;
const CTRL1_XL: u8 = 0x10;
const CTRL2_G: u8 = 0x11;
const CTRL3_C: u8 = 0x12;
const STATUS_REG: u8 = 0x1e;
const OUT_TEMP_L: u8 = 0x20;
const OUT_TEMP_H: u8 = 0x21;
const OUTX_L_G: u8 = 0x22;
const OUTZ_H_G: u8 = 0x27;
const OUTX_L_A: u8 = 0x28;
const OUTZ_H_A: u8 = 0x2d;
const FIFO_STATUS1: u8 = 0x3a;
const FIFO_STATUS2: u8 = 0x3b;
const FIFO_DATA_OUT_TAG: u8 = 0x78;
const FIFO_DATA_OUT_Z_H: u8 = 0x7e;

const IDENTITY: u8 = 0x6c;
const CTRL3_BDU: u8 = 1 << 6;
const CTRL3_H_LACTIVE: u8 = 1 << 5;
const CTRL3_IF_INC: u8 = 1 << 2;
const CTRL3_SW_RESET: u8 = 1 << 0;
const ODR_SHIFT: u8 = 4;
const FS_SHIFT: u8 = 2;
const STATUS_XLDA: u8 = 1 << 0;
const STATUS_GDA: u8 = 1 << 1;
const STATUS_TDA: u8 = 1 << 2;
const INT1_DRDY_XL: u8 = 1 << 0;
const INT1_DRDY_G: u8 = 1 << 1;
const INT1_FIFO_TH: u8 = 1 << 3;
const INT1_FIFO_OVR: u8 = 1 << 4;
const INT1_FIFO_FULL: u8 = 1 << 5;
const FIFO_MODE_BYPASS: u8 = 0b000;
const FIFO_MODE_FIFO: u8 = 0b001;
const FIFO_MODE_CONTINUOUS: u8 = 0b110;
const FIFO_STATUS2_WTM_IA: u8 = 1 << 7;
const FIFO_STATUS2_OVR_IA: u8 = 1 << 6;
const FIFO_STATUS2_FULL_IA: u8 = 1 << 5;
const TAG_GYRO: u8 = 0x01;
const TAG_ACCEL: u8 = 0x02;
const TAG_SHIFT: u8 = 3;
const POLLS: u32 = 1000;
/// A FIFO word: its tag, then three axes.
pub const WORD: usize = 7;
/// What the emulator has. The part has many more.
pub const EMUL_FIFO_WORDS: usize = 64;
/// The most samples of each the watermark can be, at nine bits of words for two sensors.
const MOST_BATCHED: i64 = 255;

/// Each accelerometer range: in g, its code in `FS_XL`, and micro-g per count.
const ACCEL_SCALES: [(i64, u8, i64); 4] = [(2, 0b00, 61), (4, 0b10, 122), (8, 0b11, 244), (16, 0b01, 488)];
/// Each gyroscope range: in degrees a second, its code in `FS_G`, and micro-degrees a second per count.
const GYRO_SCALES: [(i64, u8, i64); 4] = [
    (250, 0b00, 8750),
    (500, 0b01, 17_500),
    (1000, 0b10, 35_000),
    (2000, 0b11, 70_000),
];
/// Rates both sensors have, in millihertz, from code 1.
const RATES: [u32; 7] = [12_500, 26_000, 52_000, 104_000, 208_000, 416_000, 833_000];
const DEFAULT_RATE: usize = 3;

fn accel_value(count: i16, scale: usize) -> SensorValue {
    // Standard gravity is 9.80665 m/s^2, so a micro-g is that many micro-m/s^2.
    SensorValue::micro(i64::from(count) * ACCEL_SCALES[scale].2 * 980_665 / 100_000)
}

fn gyro_value(count: i16, scale: usize) -> SensorValue {
    // Pi over 180, to nine places.
    SensorValue::micro(i64::from(count) * GYRO_SCALES[scale].2 * 17_453_293 / 1_000_000_000)
}

fn axes(raw: &[u8]) -> [i16; 3] {
    let axis = |at: usize| i16::from_le_bytes([raw[at], raw[at + 1]]);
    [axis(0), axis(2), axis(4)]
}

/// Which of the two a channel is, and which axis, if it's one.
fn sensor_of(channel: Channel) -> Option<(u8, Option<usize>)> {
    Some(match channel {
        Channel::AccelXyz => (TAG_ACCEL, None),
        Channel::AccelX => (TAG_ACCEL, Some(0)),
        Channel::AccelY => (TAG_ACCEL, Some(1)),
        Channel::AccelZ => (TAG_ACCEL, Some(2)),
        Channel::GyroXyz => (TAG_GYRO, None),
        Channel::GyroX => (TAG_GYRO, Some(0)),
        Channel::GyroY => (TAG_GYRO, Some(1)),
        Channel::GyroZ => (TAG_GYRO, Some(2)),
        _ => return None,
    })
}

#[derive(Clone, Copy)]
struct Sample {
    gyro: [i16; 3],
    accel: [i16; 3],
    temperature: i16,
}

pub struct Lsm6dso {
    accel_scale: usize,
    gyro_scale: usize,
    rate: usize,
    /// Samples of each it interrupts at, and none if it isn't batching.
    watermark: u16,
    enabled: TriggerSet,
    sample: Option<Sample>,
}

impl Default for Lsm6dso {
    fn default() -> Self {
        Self::new()
    }
}

impl Lsm6dso {
    pub const fn new() -> Self {
        Self {
            accel_scale: 0,
            gyro_scale: 0,
            rate: DEFAULT_RATE,
            watermark: 0,
            enabled: TriggerSet::empty(),
            sample: None,
        }
    }

    fn odr(&self) -> u8 {
        (self.rate as u8 + 1) << ODR_SHIFT
    }

    fn write_ranges(&self, regs: &dyn Transport) -> Result<(), SensorError> {
        regs.write(CTRL1_XL, self.odr() | ACCEL_SCALES[self.accel_scale].1 << FS_SHIFT)?;
        regs.write(CTRL2_G, self.odr() | GYRO_SCALES[self.gyro_scale].1 << FS_SHIFT)
    }

    /// Bypass first, which empties it, then both sensors batched at their rate, continuously, the
    /// newest pushing out the oldest. The watermark is in words, which is two for each sample.
    fn write_fifo(&self, regs: &dyn Transport) -> Result<(), SensorError> {
        regs.write(FIFO_CTRL4, FIFO_MODE_BYPASS)?;
        if self.watermark == 0 {
            return regs.write(FIFO_CTRL3, 0);
        }
        let words = self.watermark * 2;
        regs.write(FIFO_CTRL1, words as u8)?;
        regs.write(FIFO_CTRL2, (words >> 8) as u8 & 1)?;
        let code = self.rate as u8 + 1;
        regs.write(FIFO_CTRL3, code << 4 | code)?;
        regs.write(FIFO_CTRL4, FIFO_MODE_CONTINUOUS)
    }

    fn write_int1(&self, regs: &dyn Transport) -> Result<(), SensorError> {
        let mut value = 0;
        if self.enabled.contains(TriggerKind::DataReady) {
            value |= INT1_DRDY_XL | INT1_DRDY_G;
        }
        if self.enabled.contains(TriggerKind::FifoWatermark) {
            value |= INT1_FIFO_TH;
        }
        if self.enabled.contains(TriggerKind::FifoFull) {
            value |= INT1_FIFO_FULL | INT1_FIFO_OVR;
        }
        regs.write(INT1_CTRL, value)
    }

    fn period_ns(&self) -> u32 {
        (1_000_000_000_000 / u64::from(RATES[self.rate])) as u32
    }
}

impl RegisterPart for Lsm6dso {
    fn style(&self) -> Style {
        Style::Plain
    }

    fn init(&mut self, regs: &dyn Transport) -> Result<(), SensorError> {
        if regs.read_u8(WHO_AM_I)? != IDENTITY {
            return Err(SensorError::WrongPart);
        }
        regs.write(CTRL3_C, CTRL3_SW_RESET | CTRL3_IF_INC)?;
        // It clears the bit itself once it's done.
        if !(0..POLLS).any(|_| regs.read_u8(CTRL3_C).is_ok_and(|ctrl| ctrl & CTRL3_SW_RESET == 0)) {
            return Err(SensorError::Device);
        }
        regs.write(CTRL3_C, CTRL3_BDU | CTRL3_IF_INC)?;
        self.write_int1(regs)?;
        self.write_fifo(regs)?;
        self.write_ranges(regs)
    }

    fn fetch(&mut self, regs: &dyn Transport) -> Result<(), SensorError> {
        let both = STATUS_XLDA | STATUS_GDA;
        if !(0..POLLS).any(|_| regs.read_u8(STATUS_REG).is_ok_and(|status| status & both == both)) {
            return Err(SensorError::Device);
        }
        let mut out = [0; 14];
        regs.read(OUT_TEMP_L, &mut out)?;
        self.sample = Some(Sample {
            temperature: i16::from_le_bytes([out[0], out[1]]),
            gyro: axes(&out[2..8]),
            accel: axes(&out[8..14]),
        });
        Ok(())
    }

    fn get(&self, channel: Channel) -> Result<SensorValue, SensorError> {
        let sample = self.sample.ok_or(SensorError::NoData)?;
        if channel == Channel::DieTemp {
            // 256 counts a degree, from 25.
            return Ok(SensorValue::micro(
                25_000_000 + i64::from(sample.temperature) * 1_000_000 / 256,
            ));
        }
        match sensor_of(channel) {
            Some((TAG_ACCEL, Some(axis))) => Ok(accel_value(sample.accel[axis], self.accel_scale)),
            Some((TAG_GYRO, Some(axis))) => Ok(gyro_value(sample.gyro[axis], self.gyro_scale)),
            _ => Err(SensorError::NotSupported),
        }
    }

    /// Full scale in the channel's unit, up to the next range that reaches it; a rate in hertz, for
    /// both, up to the next it has; and a FIFO watermark in samples of each, with none to stop.
    fn set_attribute(
        &mut self,
        regs: &dyn Transport,
        channel: Channel,
        attribute: Attribute,
        value: SensorValue,
    ) -> Result<(), SensorError> {
        let (sensor, _) = sensor_of(channel).ok_or(SensorError::NotSupported)?;
        let wanted = value.as_micro();
        match attribute {
            Attribute::FullScale if sensor == TAG_ACCEL => {
                self.accel_scale = ACCEL_SCALES
                    .iter()
                    .position(|(g, _, _)| g * 9_806_650 >= wanted)
                    .ok_or(SensorError::InvalidValue)?;
                self.write_ranges(regs)
            }
            Attribute::FullScale => {
                self.gyro_scale = GYRO_SCALES
                    .iter()
                    .position(|(dps, _, _)| dps * 17_453_293 / 1000 >= wanted)
                    .ok_or(SensorError::InvalidValue)?;
                self.write_ranges(regs)
            }
            Attribute::SamplingFrequency => {
                let millihertz = (wanted + 999) / 1000;
                self.rate = RATES
                    .iter()
                    .position(|rate| i64::from(*rate) >= millihertz)
                    .ok_or(SensorError::InvalidValue)?;
                self.write_ranges(regs)?;
                self.write_fifo(regs)
            }
            Attribute::FifoWatermark => {
                let samples = wanted / 1_000_000;
                if !(0..=MOST_BATCHED).contains(&samples) {
                    return Err(SensorError::InvalidValue);
                }
                self.watermark = samples as u16;
                self.write_fifo(regs)
            }
            _ => Err(SensorError::NotSupported),
        }
    }

    fn get_attribute(
        &mut self,
        _regs: &dyn Transport,
        channel: Channel,
        attribute: Attribute,
    ) -> Result<SensorValue, SensorError> {
        let (sensor, _) = sensor_of(channel).ok_or(SensorError::NotSupported)?;
        match attribute {
            Attribute::FullScale if sensor == TAG_ACCEL => {
                Ok(SensorValue::micro(ACCEL_SCALES[self.accel_scale].0 * 9_806_650))
            }
            Attribute::FullScale => Ok(SensorValue::micro(GYRO_SCALES[self.gyro_scale].0 * 17_453_293 / 1000)),
            Attribute::SamplingFrequency => Ok(SensorValue::micro(i64::from(RATES[self.rate]) * 1000)),
            Attribute::FifoWatermark => Ok(SensorValue::whole(i64::from(self.watermark))),
            _ => Err(SensorError::NotSupported),
        }
    }

    fn triggers(&self) -> TriggerSet {
        TriggerSet::empty()
            .with(TriggerKind::DataReady)
            .with(TriggerKind::FifoWatermark)
            .with(TriggerKind::FifoFull)
    }

    fn enable_trigger(&mut self, regs: &dyn Transport, kind: TriggerKind, on: bool) -> Result<(), SensorError> {
        if !self.triggers().contains(kind) {
            return Err(SensorError::NotSupported);
        }
        if on && kind != TriggerKind::DataReady && self.watermark == 0 {
            return Err(SensorError::InvalidValue);
        }
        self.enabled = if on {
            self.enabled.with(kind)
        } else {
            self.enabled.without(kind)
        };
        self.write_int1(regs)
    }

    fn pending(&mut self, regs: &dyn Transport) -> Result<TriggerSet, SensorError> {
        let mut fired = TriggerSet::empty();
        if self.enabled.contains(TriggerKind::DataReady) && regs.read_u8(STATUS_REG)? & (STATUS_XLDA | STATUS_GDA) != 0
        {
            fired = fired.with(TriggerKind::DataReady);
        }
        if self.watermark > 0 {
            let status = regs.read_u8(FIFO_STATUS2)?;
            if status & FIFO_STATUS2_WTM_IA != 0 {
                fired = fired.with(TriggerKind::FifoWatermark);
            }
            if status & (FIFO_STATUS2_FULL_IA | FIFO_STATUS2_OVR_IA) != 0 {
                fired = fired.with(TriggerKind::FifoFull);
            }
        }
        Ok(fired.intersect(self.enabled))
    }

    /// Batching, every word in the FIFO, a word at a time; otherwise the outputs, as two words
    /// tagged as the FIFO would, so that one decoder does for both.
    fn read_raw(&mut self, regs: &dyn Transport, out: &mut [u8]) -> Result<Header, SensorError> {
        let room = out.len() / WORD;
        let words = if self.watermark > 0 {
            let mut status = [0; 2];
            regs.read(FIFO_STATUS1, &mut status)?;
            let held = usize::from(status[1] & 3) << 8 | usize::from(status[0]);
            if held > 0 && room == 0 {
                return Err(SensorError::NoSpace);
            }
            let words = held.min(room);
            for word in out.as_chunks_mut::<WORD>().0.iter_mut().take(words) {
                regs.read(FIFO_DATA_OUT_TAG, word)?;
            }
            words
        } else {
            if room < 2 {
                return Err(SensorError::NoSpace);
            }
            let mut both = [0; 12];
            regs.read(OUTX_L_G, &mut both)?;
            out[0] = TAG_GYRO << TAG_SHIFT;
            out[1..7].copy_from_slice(&both[..6]);
            out[7] = TAG_ACCEL << TAG_SHIFT;
            out[8..14].copy_from_slice(&both[6..]);
            2
        };
        let count = |tag: u8| Lsm6dsoDecoder::words(&out[..words * WORD], tag).count();
        Ok(Header {
            part: PART_LSM6DSO,
            config: [self.accel_scale as u8, self.gyro_scale as u8, 0],
            samples: count(TAG_ACCEL).max(count(TAG_GYRO)) as u16,
            length: (words * WORD) as u16,
            timestamp_ns: 0,
            period_ns: self.period_ns(),
        })
    }

    fn decoder(&self) -> Option<&'static dyn Decoder> {
        Some(&DECODER)
    }

    fn watermark(&self) -> u16 {
        self.watermark.max(1)
    }
}

/// Makes values of FIFO words, skipping the kinds it doesn't know, at the ranges the header says.
pub struct Lsm6dsoDecoder;

/// A buffer the decoder's checked, and which of the two and which axis it's asked for.
struct Opened<'a> {
    header: Header,
    body: &'a [u8],
    tag: u8,
    axis: Option<usize>,
}

pub static DECODER: Lsm6dsoDecoder = Lsm6dsoDecoder;

impl Lsm6dsoDecoder {
    fn open(buffer: &[u8], channel: Channel) -> Result<Opened<'_>, SensorError> {
        let (header, body) = Header::parse(buffer)?;
        let in_range =
            usize::from(header.config[0]) < ACCEL_SCALES.len() && usize::from(header.config[1]) < GYRO_SCALES.len();
        if header.part != PART_LSM6DSO || !in_range {
            return Err(SensorError::WrongPart);
        }
        if body.len() % WORD != 0 {
            return Err(SensorError::InvalidValue);
        }
        let (tag, axis) = sensor_of(channel).ok_or(SensorError::NotSupported)?;
        Ok(Opened {
            header,
            body,
            tag,
            axis,
        })
    }

    fn words(body: &[u8], tag: u8) -> impl Iterator<Item = &[u8; WORD]> {
        body.as_chunks::<WORD>()
            .0
            .iter()
            .filter(move |word| word[0] >> TAG_SHIFT == tag)
    }
}

impl Decoder for Lsm6dsoDecoder {
    fn frame_count(&self, buffer: &[u8], channel: Channel) -> Result<usize, SensorError> {
        let opened = Self::open(buffer, channel)?;
        Ok(Self::words(opened.body, opened.tag).count())
    }

    fn decode(
        &self,
        buffer: &[u8],
        channel: Channel,
        cursor: &mut usize,
        out: &mut [Frame],
    ) -> Result<usize, SensorError> {
        let Opened {
            header,
            body,
            tag,
            axis,
        } = Self::open(buffer, channel)?;
        let count = Self::words(body, tag).count();
        let value = |count: i16| match tag {
            TAG_ACCEL => accel_value(count, usize::from(header.config[0])),
            _ => gyro_value(count, usize::from(header.config[1])),
        };
        let mut written = 0;
        for (slot, word) in out.iter_mut().zip(Self::words(body, tag).skip(*cursor)) {
            let raw = axes(&word[1..]);
            let values = match axis {
                Some(axis) => [value(raw[axis]), SensorValue::default(), SensorValue::default()],
                None => raw.map(value),
            };
            *slot = Frame {
                timestamp_ns: header.timestamp_of(*cursor, count),
                values,
            };
            *cursor += 1;
            written += 1;
        }
        Ok(written)
    }
}

/// An LSM6DSO from its datasheet. Each `push` is a sample of both at their rate: into the outputs,
/// and into the FIFO as a gyroscope word then an accelerometer word if it's batching them. `int1`
/// is its interrupt line.
pub struct Emul {
    regs: [u8; 0x80],
    out_gyro: [i16; 3],
    out_accel: [i16; 3],
    temperature: i16,
    status: u8,
    reset_polls: u32,
    fifo: [[u8; WORD]; EMUL_FIFO_WORDS],
    fifo_head: usize,
    fifo_len: usize,
    /// The word being read out, from when its tag's read.
    reading: [u8; WORD],
    overrun: bool,
    tag_count: u8,
    /// Samples it had no room for.
    pub lost: u32,
}

const fn defaults() -> [u8; 0x80] {
    let mut regs = [0; 0x80];
    regs[CTRL3_C as usize] = CTRL3_IF_INC;
    regs
}

impl Emul {
    pub const fn new() -> Self {
        Self {
            regs: defaults(),
            out_gyro: [0; 3],
            out_accel: [0; 3],
            temperature: 0,
            status: 0,
            reset_polls: 0,
            fifo: [[0; WORD]; EMUL_FIFO_WORDS],
            fifo_head: 0,
            fifo_len: 0,
            reading: [0; WORD],
            overrun: false,
            tag_count: 0,
            lost: 0,
        }
    }

    fn fifo_mode(&self) -> u8 {
        self.regs[FIFO_CTRL4 as usize] & 7
    }

    fn watermark_words(&self) -> usize {
        usize::from(self.regs[FIFO_CTRL2 as usize] & 1) << 8 | usize::from(self.regs[FIFO_CTRL1 as usize])
    }

    /// How many words its FIFO holds.
    pub fn held(&self) -> usize {
        self.fifo_len
    }

    fn accel_scale(&self) -> usize {
        let code = self.regs[CTRL1_XL as usize] >> FS_SHIFT & 3;
        ACCEL_SCALES.iter().position(|(_, c, _)| *c == code).unwrap_or(0)
    }

    fn gyro_scale(&self) -> usize {
        usize::from(self.regs[CTRL2_G as usize] >> FS_SHIFT & 3)
    }

    /// A sample in its own counts.
    pub fn push(&mut self, accel: [i16; 3], gyro: [i16; 3]) {
        let accel_on = self.regs[CTRL1_XL as usize] >> ODR_SHIFT != 0;
        let gyro_on = self.regs[CTRL2_G as usize] >> ODR_SHIFT != 0;
        if accel_on {
            self.out_accel = accel;
            self.status |= STATUS_XLDA | STATUS_TDA;
        }
        if gyro_on {
            self.out_gyro = gyro;
            self.status |= STATUS_GDA;
        }
        let batched = self.regs[FIFO_CTRL3 as usize];
        if self.fifo_mode() == FIFO_MODE_BYPASS {
            return;
        }
        self.tag_count = (self.tag_count + 1) % 4;
        if gyro_on && batched >> 4 != 0 {
            self.batch(TAG_GYRO, gyro);
        }
        if accel_on && batched & 0xf != 0 {
            self.batch(TAG_ACCEL, accel);
        }
    }

    /// A sample in m/s^2 and rad/s, in millionths, at the ranges it's been set to.
    pub fn push_micro(&mut self, accel: [i64; 3], gyro: [i64; 3]) {
        let per_accel = accel_value(1000, self.accel_scale()).as_micro();
        let per_gyro = gyro_value(1000, self.gyro_scale()).as_micro();
        let clamp = |value: i64| value.clamp(i64::from(i16::MIN), i64::from(i16::MAX)) as i16;
        let counts =
            |values: [i64; 3], per: i64| values.map(|value| clamp((value * 1000 + per / 2 * value.signum()) / per));
        self.push(counts(accel, per_accel), counts(gyro, per_gyro));
    }

    fn batch(&mut self, tag: u8, axes: [i16; 3]) {
        if self.fifo_len == EMUL_FIFO_WORDS {
            self.lost += 1;
            self.overrun = true;
            if self.fifo_mode() == FIFO_MODE_FIFO {
                return;
            }
            self.fifo_head = (self.fifo_head + 1) % EMUL_FIFO_WORDS;
            self.fifo_len -= 1;
        }
        let mut word = [0; WORD];
        let tag_byte = tag << TAG_SHIFT | self.tag_count << 1;
        word[0] = tag_byte | (tag_byte.count_ones() as u8 & 1);
        for (at, axis) in axes.iter().enumerate() {
            word[1 + 2 * at..3 + 2 * at].copy_from_slice(&axis.to_le_bytes());
        }
        self.fifo[(self.fifo_head + self.fifo_len) % EMUL_FIFO_WORDS] = word;
        self.fifo_len += 1;
    }

    fn fifo_status2(&self) -> u8 {
        let mut status = (self.fifo_len >> 8) as u8 & 3;
        let watermark = self.watermark_words();
        if self.fifo_mode() != FIFO_MODE_BYPASS && watermark > 0 && self.fifo_len >= watermark {
            status |= FIFO_STATUS2_WTM_IA;
        }
        if self.overrun {
            status |= FIFO_STATUS2_OVR_IA;
        }
        if self.fifo_len == EMUL_FIFO_WORDS {
            status |= FIFO_STATUS2_FULL_IA;
        }
        status
    }

    /// Its INT1 pin's level: active high unless `H_LACTIVE` says otherwise.
    pub fn int1(&self) -> bool {
        let routed = self.regs[INT1_CTRL as usize];
        let fifo = self.fifo_status2();
        let active = (routed & INT1_DRDY_XL != 0 && self.status & STATUS_XLDA != 0)
            || (routed & INT1_DRDY_G != 0 && self.status & STATUS_GDA != 0)
            || (routed & INT1_FIFO_TH != 0 && fifo & FIFO_STATUS2_WTM_IA != 0)
            || (routed & INT1_FIFO_OVR != 0 && fifo & FIFO_STATUS2_OVR_IA != 0)
            || (routed & INT1_FIFO_FULL != 0 && fifo & FIFO_STATUS2_FULL_IA != 0);
        active != (self.regs[CTRL3_C as usize] & CTRL3_H_LACTIVE != 0)
    }

    /// An output byte. Reading an axis's top byte is what says it's been read.
    fn output(&mut self, register: u8) -> u8 {
        let (base, values) = if register <= OUTZ_H_G {
            (OUTX_L_G, self.out_gyro)
        } else {
            (OUTX_L_A, self.out_accel)
        };
        let index = usize::from(register - base);
        match register {
            OUTZ_H_G => self.status &= !STATUS_GDA,
            OUTZ_H_A => self.status &= !STATUS_XLDA,
            _ => {}
        }
        values[index / 2].to_le_bytes()[index % 2]
    }
}

impl Default for Emul {
    fn default() -> Self {
        Self::new()
    }
}

impl RegisterModel for Emul {
    /// On I2C it moves on with `IF_INC`, which is on from reset.
    fn advance(&self, _pointer: u8, _first_byte: u8) -> bool {
        self.regs[CTRL3_C as usize] & CTRL3_IF_INC != 0
    }

    fn read_register(&mut self, register: u8) -> u8 {
        match register {
            WHO_AM_I => IDENTITY,
            CTRL3_C => {
                if self.reset_polls > 0 {
                    self.reset_polls -= 1;
                    if self.reset_polls == 0 {
                        self.regs = defaults();
                    }
                    return CTRL3_SW_RESET | CTRL3_IF_INC;
                }
                self.regs[CTRL3_C as usize]
            }
            STATUS_REG => self.status,
            OUT_TEMP_L => self.temperature.to_le_bytes()[0],
            OUT_TEMP_H => {
                self.status &= !STATUS_TDA;
                self.temperature.to_le_bytes()[1]
            }
            OUTX_L_G..=OUTZ_H_A => self.output(register),
            FIFO_STATUS1 => self.fifo_len as u8,
            FIFO_STATUS2 => self.fifo_status2(),
            FIFO_DATA_OUT_TAG..=FIFO_DATA_OUT_Z_H => {
                let index = usize::from(register - FIFO_DATA_OUT_TAG);
                if index == 0 {
                    self.reading = if self.fifo_len > 0 {
                        self.fifo[self.fifo_head]
                    } else {
                        [0; WORD]
                    };
                }
                if index == WORD - 1 && self.fifo_len > 0 {
                    self.fifo_head = (self.fifo_head + 1) % EMUL_FIFO_WORDS;
                    self.fifo_len -= 1;
                    self.overrun = false;
                }
                self.reading[index]
            }
            _ => self.regs.get(usize::from(register)).copied().unwrap_or(0),
        }
    }

    fn write_register(&mut self, register: u8, value: u8) {
        let Some(slot) = self.regs.get_mut(usize::from(register)) else {
            return;
        };
        *slot = value;
        match register {
            CTRL3_C if value & CTRL3_SW_RESET != 0 => {
                // It takes a few looks before it's done, and then everything's as it was.
                self.reset_polls = 3;
                self.status = 0;
                self.fifo_len = 0;
                self.overrun = false;
            }
            FIFO_CTRL4 if value & 7 == FIFO_MODE_BYPASS => {
                self.fifo_len = 0;
                self.fifo_head = 0;
                self.overrun = false;
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::emul::{HostBus, RegisterTarget};
    use super::super::emul_spi::{SpiHost, SpiRegisterTarget};
    use super::super::read::{HEADER_LEN, encode, for_each_frame};
    use super::*;
    use std::vec::Vec;

    fn on_spi() -> (SpiHost<Emul>, Lsm6dso) {
        let bus = SpiHost::new(SpiRegisterTarget::new(Emul::new(), Style::Plain));
        let mut part = Lsm6dso::new();
        RegisterPart::init(&mut part, &bus.registers(Style::Plain)).unwrap();
        (bus, part)
    }

    fn frames(buffer: &[u8], channel: Channel) -> Vec<Frame> {
        let mut out = Vec::new();
        for_each_frame(&DECODER, buffer, channel, |frame| out.push(frame)).unwrap();
        out
    }

    #[test]
    fn it_is_reset_and_waited_for_and_set_up() {
        let (bus, _) = on_spi();
        bus.target(|target| {
            let regs = &target.model.regs;
            assert_eq!(regs[CTRL3_C as usize], CTRL3_BDU | CTRL3_IF_INC);
            assert_eq!(regs[CTRL1_XL as usize] >> ODR_SHIFT, 4, "104 Hz");
            assert_eq!(regs[CTRL2_G as usize] >> ODR_SHIFT, 4);
            assert_eq!(target.model.reset_polls, 0, "waited until it had finished");
        });
        assert_eq!(bus.violations(), 0);
    }

    #[test]
    fn a_fetch_has_both_and_the_temperature_in_their_units() {
        let (bus, mut part) = on_spi();
        let regs = bus.registers(Style::Plain);
        bus.target(|target| {
            target.model.temperature = 512;
            target.model.push([16384, -16384, 0], [1000, 0, -1000]);
        });
        RegisterPart::fetch(&mut part, &regs).unwrap();
        // 16384 counts at 61 micro-g is 0.999 g.
        assert_eq!(
            RegisterPart::get(&part, Channel::AccelX),
            Ok(SensorValue::micro(16384 * 61 * 980_665 / 100_000))
        );
        assert_eq!(
            RegisterPart::get(&part, Channel::AccelY).unwrap().as_micro(),
            -9_801_001
        );
        // 1000 counts at 8.75 mdps is 8.75 degrees a second.
        assert_eq!(RegisterPart::get(&part, Channel::GyroX).unwrap().as_micro(), 152_716);
        assert_eq!(RegisterPart::get(&part, Channel::GyroZ).unwrap().as_micro(), -152_716);
        assert_eq!(RegisterPart::get(&part, Channel::DieTemp), Ok(SensorValue::whole(27)));
        // Both read, so neither says it's ready.
        assert_eq!(RegisterPart::fetch(&mut part, &regs), Err(SensorError::Device));
    }

    #[test]
    fn ranges_go_to_the_part_and_change_what_a_count_is() {
        let (bus, mut part) = on_spi();
        let regs = bus.registers(Style::Plain);
        part.set_attribute(&regs, Channel::AccelXyz, Attribute::FullScale, SensorValue::whole(70))
            .unwrap();
        part.set_attribute(&regs, Channel::GyroXyz, Attribute::FullScale, SensorValue::whole(30))
            .unwrap();
        bus.target(|target| {
            assert_eq!(
                target.model.regs[CTRL1_XL as usize] >> FS_SHIFT & 3,
                0b11,
                "8 g, which isn't in order"
            );
            assert_eq!(target.model.regs[CTRL2_G as usize] >> FS_SHIFT & 3, 0b11, "2000 dps");
            target.model.push([1000, 0, 0], [1000, 0, 0]);
        });
        RegisterPart::fetch(&mut part, &regs).unwrap();
        assert_eq!(
            RegisterPart::get(&part, Channel::AccelX),
            Ok(SensorValue::micro(1000 * 244 * 980_665 / 100_000))
        );
        assert_eq!(
            RegisterPart::get(&part, Channel::GyroX),
            Ok(SensorValue::micro(1000 * 70_000 * 17_453_293 / 1_000_000_000))
        );
        assert_eq!(
            part.set_attribute(&regs, Channel::GyroX, Attribute::FullScale, SensorValue::whole(100)),
            Err(SensorError::InvalidValue)
        );
        assert_eq!(
            part.get_attribute(&regs, Channel::AccelX, Attribute::FullScale),
            Ok(SensorValue::micro(8 * 9_806_650))
        );
    }

    #[test]
    fn a_batch_is_both_sensors_in_order_each_a_period_apart() {
        let (bus, mut part) = on_spi();
        let regs = bus.registers(Style::Plain);
        part.set_attribute(
            &regs,
            Channel::AccelXyz,
            Attribute::FifoWatermark,
            SensorValue::whole(4),
        )
        .unwrap();
        part.enable_trigger(&regs, TriggerKind::FifoWatermark, true).unwrap();
        for at in 0..3i16 {
            bus.target(|target| target.model.push([at, 0, 0], [0, at, 0]));
        }
        assert!(!bus.target(|target| target.model.int1()));
        for at in 3..6i16 {
            bus.target(|target| target.model.push([at, 0, 0], [0, at, 0]));
        }
        assert!(bus.target(|target| target.model.int1()), "four of each is eight words");
        assert_eq!(
            part.pending(&regs),
            Ok(TriggerSet::empty().with(TriggerKind::FifoWatermark))
        );
        let mut buffer = [0; HEADER_LEN + EMUL_FIFO_WORDS * WORD];
        let length = encode(&mut part, &regs, &mut buffer, Some(50_000_000), 0).unwrap();
        assert!(!bus.target(|target| target.model.int1()));
        let accel = frames(&buffer[..length], Channel::AccelXyz);
        let gyro = frames(&buffer[..length], Channel::GyroXyz);
        assert_eq!((accel.len(), gyro.len()), (6, 6));
        let period = 9_615_384;
        for at in 0..6 {
            assert_eq!(accel[at].values[0], accel_value(at as i16, 0));
            assert_eq!(gyro[at].values[1], gyro_value(at as i16, 0));
            // The interrupt at four, and two since.
            let expected = 50_000_000 + 2 * period - (5 - at as u64) * period;
            assert_eq!(accel[at].timestamp_ns, expected);
            assert_eq!(gyro[at].timestamp_ns, expected);
        }
        assert_eq!(DECODER.frame_count(&buffer[..length], Channel::GyroY), Ok(6));
        assert_eq!(
            DECODER.frame_count(&buffer[..length], Channel::Pressure),
            Err(SensorError::NotSupported)
        );
    }

    #[test]
    fn a_continuous_fifo_keeps_the_newest_and_says_it_overran() {
        let (bus, mut part) = on_spi();
        let regs = bus.registers(Style::Plain);
        part.set_attribute(
            &regs,
            Channel::GyroXyz,
            Attribute::FifoWatermark,
            SensorValue::whole(16),
        )
        .unwrap();
        part.enable_trigger(&regs, TriggerKind::FifoFull, true).unwrap();
        for at in 0..40i16 {
            bus.target(|target| target.model.push([at, 0, 0], [at, 0, 0]));
        }
        assert!(bus.target(|target| target.model.int1()));
        assert!(part.pending(&regs).unwrap().contains(TriggerKind::FifoFull));
        let mut buffer = [0; HEADER_LEN + EMUL_FIFO_WORDS * WORD];
        let length = encode(&mut part, &regs, &mut buffer, None, 0).unwrap();
        let accel = frames(&buffer[..length], Channel::AccelX);
        assert_eq!(accel.len(), EMUL_FIFO_WORDS / 2);
        assert_eq!(accel[0].values[0], accel_value(8, 0));
        assert_eq!(accel.last().unwrap().values[0], accel_value(39, 0));
        assert!(!bus.target(|target| target.model.int1()));
    }

    #[test]
    fn data_ready_is_up_until_both_have_been_read() {
        let (bus, mut part) = on_spi();
        let regs = bus.registers(Style::Plain);
        assert_eq!(
            part.enable_trigger(&regs, TriggerKind::FifoWatermark, true),
            Err(SensorError::InvalidValue)
        );
        assert_eq!(
            part.enable_trigger(&regs, TriggerKind::Threshold, true),
            Err(SensorError::NotSupported)
        );
        part.enable_trigger(&regs, TriggerKind::DataReady, true).unwrap();
        bus.target(|target| target.model.push([1, 2, 3], [4, 5, 6]));
        assert!(bus.target(|target| target.model.int1()));
        let mut buffer = [0; HEADER_LEN + 2 * WORD];
        let length = encode(&mut part, &regs, &mut buffer, Some(7), 99).unwrap();
        assert!(!bus.target(|target| target.model.int1()));
        let gyro = frames(&buffer[..length], Channel::GyroXyz);
        assert_eq!(gyro.len(), 1);
        assert_eq!(gyro[0].values, [4, 5, 6].map(|count| gyro_value(count, 0)));
        assert_eq!(gyro[0].timestamp_ns, 7, "at the interrupt");
        assert_eq!(
            encode(&mut part, &regs, &mut [0; HEADER_LEN + WORD], None, 0),
            Err(SensorError::NoSpace)
        );
    }

    #[test]
    fn values_in_si_go_in_at_its_range_and_come_back_out() {
        let (bus, mut part) = on_spi();
        let regs = bus.registers(Style::Plain);
        bus.target(|target| target.model.push_micro([0, 0, 9_806_650], [1_000_000, -500_000, 0]));
        RegisterPart::fetch(&mut part, &regs).unwrap();
        let close = |channel: Channel, expected: i64, within: i64| {
            let got = RegisterPart::get(&part, channel).unwrap().as_micro();
            assert!((got - expected).abs() <= within, "{channel:?}: {got}");
        };
        close(Channel::AccelZ, 9_806_650, 600);
        close(Channel::GyroX, 1_000_000, 153);
        close(Channel::GyroY, -500_000, 153);
    }

    #[test]
    fn on_i2c_it_is_the_same_part() {
        use super::super::SensorPart;
        let bus = HostBus::new(RegisterTarget::new(Emul::new(), 0x6a));
        let mut part = super::super::transport::OnI2c::new(Lsm6dso::new(), 0x6a);
        SensorPart::init(&mut part, &bus).unwrap();
        bus.target(|target| target.model.push([100, 200, 300], [-1, -2, -3]));
        SensorPart::fetch(&mut part, &bus).unwrap();
        assert_eq!(SensorPart::get(&part, Channel::AccelZ), Ok(accel_value(300, 0)));
        assert_eq!(SensorPart::get(&part, Channel::GyroY), Ok(gyro_value(-2, 0)));
    }
}
