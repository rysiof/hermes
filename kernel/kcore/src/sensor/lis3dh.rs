//! ST's LIS3DH accelerometer, as Zephyr's `lis2dh` drives it, in its 12-bit mode, on I2C or SPI, with
//! its interrupt line, its 32-sample FIFO and a threshold on any axis. **This has only ever run
//! against `Emul`**, so it's *model*.
//!
//! What the emulator does that the datasheet leaves room for: the watermark flag is up from as many
//! samples as the threshold on, as LIS2DH12's datasheet words it, of the same family; a burst read of
//! the outputs goes round from `OUT_Z_H` to `OUT_X_L` with the FIFO on, as ST's application note
//! AN3308 says; and a threshold compares each axis's magnitude.

use super::emul::RegisterModel;
use super::read::{Decoder, Frame, Header, PART_LIS3DH};
use super::transport::{I2C_INCREMENT, RegisterPart, Style, Transport};
use super::trigger::{TriggerKind, TriggerSet};
use super::{Attribute, Channel, SensorError, SensorValue};

const WHO_AM_I: u8 = 0x0f;
const CTRL_REG1: u8 = 0x20;
const CTRL_REG3: u8 = 0x22;
const CTRL_REG4: u8 = 0x23;
const CTRL_REG5: u8 = 0x24;
const STATUS_REG: u8 = 0x27;
const OUT_X_L: u8 = 0x28;
const OUT_Z_H: u8 = 0x2d;
const FIFO_CTRL_REG: u8 = 0x2e;
const FIFO_SRC_REG: u8 = 0x2f;
const INT1_CFG: u8 = 0x30;
const INT1_SRC: u8 = 0x31;
const INT1_THS: u8 = 0x32;

const IDENTITY: u8 = 0x33;
const CTRL1_ALL_AXES: u8 = 0x07;
const CTRL1_ODR_SHIFT: u8 = 4;
const CTRL3_I1_IA1: u8 = 1 << 6;
const CTRL3_I1_ZYXDA: u8 = 1 << 4;
const CTRL3_I1_WTM: u8 = 1 << 2;
const CTRL3_I1_OVERRUN: u8 = 1 << 1;
const CTRL4_BDU: u8 = 1 << 7;
const CTRL4_HR: u8 = 1 << 3;
const CTRL4_FS_SHIFT: u8 = 4;
const CTRL5_FIFO_EN: u8 = 1 << 6;
const CTRL5_LIR_INT1: u8 = 1 << 3;
const STATUS_ZYXDA: u8 = 1 << 3;
const FIFO_MODE_SHIFT: u8 = 6;
const FIFO_MODE_BYPASS: u8 = 0;
const FIFO_MODE_FIFO: u8 = 1;
const FIFO_MODE_STREAM: u8 = 2;
const FIFO_FTH_MASK: u8 = 0x1f;
const FIFO_SRC_WTM: u8 = 1 << 7;
const FIFO_SRC_OVRN: u8 = 1 << 6;
const FIFO_SRC_EMPTY: u8 = 1 << 5;
/// High events on each axis, or'd together, which is `AOI` clear.
const INT1_CFG_HIGH_EVENTS: u8 = 1 << 5 | 1 << 3 | 1 << 1;
const INT1_SRC_IA: u8 = 1 << 6;
const POLLS: u32 = 1000;
pub const FIFO_DEPTH: usize = 32;
const FRAME: usize = 6;

/// For each full scale in g: milli-g per count at 12 bits, and per count of `INT1_THS`.
const SCALES: [(i64, i64, i64); 4] = [(2, 1, 16), (4, 2, 32), (8, 4, 62), (16, 12, 186)];

/// `CTRL_REG1`'s rates, in hertz, from code 1. Zero is off.
const RATES: [u32; 7] = [1, 10, 25, 50, 100, 200, 400];
const DEFAULT_RATE: usize = 4;

/// The standard one, in millionths of a m/s^2 per milli-g.
const MICRO_MS2_PER_MG: i64 = 9807;

const fn axis_of(channel: Channel) -> Option<usize> {
    match channel {
        Channel::AccelX => Some(0),
        Channel::AccelY => Some(1),
        Channel::AccelZ => Some(2),
        _ => None,
    }
}

const fn is_accel(channel: Channel) -> bool {
    matches!(
        channel,
        Channel::AccelX | Channel::AccelY | Channel::AccelZ | Channel::AccelXyz
    )
}

fn to_value(count: i16, scale: usize) -> SensorValue {
    SensorValue::micro(i64::from(count) * SCALES[scale].1 * MICRO_MS2_PER_MG)
}

/// Left justified, so the bottom four bits of each are nothing in this mode.
fn counts(raw: &[u8]) -> [i16; 3] {
    let axis = |at: usize| i16::from_le_bytes([raw[at], raw[at + 1]]) >> 4;
    [axis(0), axis(2), axis(4)]
}

pub struct Lis3dh {
    scale: usize,
    rate: usize,
    /// Samples the FIFO interrupts at, and none if it's off.
    watermark: u16,
    enabled: TriggerSet,
    threshold: u8,
    sample: Option<[i16; 3]>,
}

impl Default for Lis3dh {
    fn default() -> Self {
        Self::new()
    }
}

impl Lis3dh {
    pub const fn new() -> Self {
        Self {
            scale: 0,
            rate: DEFAULT_RATE,
            watermark: 0,
            enabled: TriggerSet::empty(),
            threshold: 0,
            sample: None,
        }
    }

    fn write_ctrl1(&self, regs: &dyn Transport) -> Result<(), SensorError> {
        regs.write(CTRL_REG1, (self.rate as u8 + 1) << CTRL1_ODR_SHIFT | CTRL1_ALL_AXES)
    }

    fn write_ctrl4(&self, regs: &dyn Transport) -> Result<(), SensorError> {
        regs.write(CTRL_REG4, CTRL4_BDU | CTRL4_HR | (self.scale as u8) << CTRL4_FS_SHIFT)
    }

    fn write_ctrl3(&self, regs: &dyn Transport) -> Result<(), SensorError> {
        let mut value = 0;
        for (kind, bit) in [
            (TriggerKind::DataReady, CTRL3_I1_ZYXDA),
            (TriggerKind::Threshold, CTRL3_I1_IA1),
            (TriggerKind::FifoWatermark, CTRL3_I1_WTM),
            (TriggerKind::FifoFull, CTRL3_I1_OVERRUN),
        ] {
            if self.enabled.contains(kind) {
                value |= bit;
            }
        }
        regs.write(CTRL_REG3, value)
    }

    fn write_ctrl5(&self, regs: &dyn Transport) -> Result<(), SensorError> {
        let mut value = CTRL5_LIR_INT1;
        if self.watermark > 0 {
            value |= CTRL5_FIFO_EN;
        }
        regs.write(CTRL_REG5, value)
    }

    /// Bypass first, which empties it, then streaming, where the newest pushes out the oldest.
    fn write_fifo(&self, regs: &dyn Transport) -> Result<(), SensorError> {
        regs.write(FIFO_CTRL_REG, FIFO_MODE_BYPASS << FIFO_MODE_SHIFT)?;
        if self.watermark > 0 {
            regs.write(
                FIFO_CTRL_REG,
                FIFO_MODE_STREAM << FIFO_MODE_SHIFT | self.watermark as u8 & FIFO_FTH_MASK,
            )?;
        }
        Ok(())
    }

    fn period_ns(&self) -> u32 {
        1_000_000_000 / RATES[self.rate]
    }
}

impl RegisterPart for Lis3dh {
    fn style(&self) -> Style {
        Style::IncrementBit
    }

    fn init(&mut self, regs: &dyn Transport) -> Result<(), SensorError> {
        if regs.read_u8(WHO_AM_I)? != IDENTITY {
            return Err(SensorError::WrongPart);
        }
        self.write_ctrl4(regs)?;
        self.write_ctrl3(regs)?;
        self.write_ctrl5(regs)?;
        self.write_fifo(regs)?;
        self.write_ctrl1(regs)
    }

    fn fetch(&mut self, regs: &dyn Transport) -> Result<(), SensorError> {
        if !(0..POLLS).any(|_| regs.read_u8(STATUS_REG).is_ok_and(|status| status & STATUS_ZYXDA != 0)) {
            return Err(SensorError::Device);
        }
        let mut out = [0; FRAME];
        regs.read(OUT_X_L, &mut out)?;
        self.sample = Some(counts(&out));
        Ok(())
    }

    fn get(&self, channel: Channel) -> Result<SensorValue, SensorError> {
        let sample = self.sample.ok_or(SensorError::NoData)?;
        let index = axis_of(channel).ok_or(SensorError::NotSupported)?;
        Ok(to_value(sample[index], self.scale))
    }

    /// Full scale in m/s^2, up to the next range that can reach it; a threshold in m/s^2, down to a
    /// step of the part's; a rate in hertz, up to the next it has; and a FIFO watermark in samples,
    /// up to 31, with none turning the FIFO off.
    fn set_attribute(
        &mut self,
        regs: &dyn Transport,
        channel: Channel,
        attribute: Attribute,
        value: SensorValue,
    ) -> Result<(), SensorError> {
        if !is_accel(channel) {
            return Err(SensorError::NotSupported);
        }
        let wanted = value.as_micro();
        match attribute {
            Attribute::FullScale => {
                self.scale = SCALES
                    .iter()
                    .position(|(g, _, _)| g * 1000 * MICRO_MS2_PER_MG >= wanted)
                    .ok_or(SensorError::InvalidValue)?;
                self.write_ctrl4(regs)
            }
            Attribute::UpperThreshold => {
                let step = SCALES[self.scale].2 * MICRO_MS2_PER_MG;
                let code = wanted / step;
                if !(0..=0x7f).contains(&code) {
                    return Err(SensorError::InvalidValue);
                }
                self.threshold = code as u8;
                regs.write(INT1_THS, self.threshold)
            }
            Attribute::SamplingFrequency => {
                let hertz = (value.as_micro() + 999_999) / 1_000_000;
                self.rate = RATES
                    .iter()
                    .position(|rate| i64::from(*rate) >= hertz)
                    .ok_or(SensorError::InvalidValue)?;
                self.write_ctrl1(regs)
            }
            Attribute::FifoWatermark => {
                let samples = value.as_micro() / 1_000_000;
                if !(0..i64::from(FIFO_FTH_MASK) + 1).contains(&samples) {
                    return Err(SensorError::InvalidValue);
                }
                self.watermark = samples as u16;
                self.write_ctrl5(regs)?;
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
        if !is_accel(channel) {
            return Err(SensorError::NotSupported);
        }
        match attribute {
            Attribute::FullScale => Ok(SensorValue::micro(SCALES[self.scale].0 * 1000 * MICRO_MS2_PER_MG)),
            Attribute::UpperThreshold => Ok(SensorValue::micro(
                i64::from(self.threshold) * SCALES[self.scale].2 * MICRO_MS2_PER_MG,
            )),
            Attribute::SamplingFrequency => Ok(SensorValue::whole(i64::from(RATES[self.rate]))),
            Attribute::FifoWatermark => Ok(SensorValue::whole(i64::from(self.watermark))),
            _ => Err(SensorError::NotSupported),
        }
    }

    fn triggers(&self) -> TriggerSet {
        TriggerSet::empty()
            .with(TriggerKind::DataReady)
            .with(TriggerKind::Threshold)
            .with(TriggerKind::FifoWatermark)
            .with(TriggerKind::FifoFull)
    }

    fn enable_trigger(&mut self, regs: &dyn Transport, kind: TriggerKind, on: bool) -> Result<(), SensorError> {
        if !self.triggers().contains(kind) {
            return Err(SensorError::NotSupported);
        }
        let batching = matches!(kind, TriggerKind::FifoWatermark | TriggerKind::FifoFull);
        if on && batching && self.watermark == 0 {
            // A FIFO that's off never fills.
            return Err(SensorError::InvalidValue);
        }
        self.enabled = if on {
            self.enabled.with(kind)
        } else {
            self.enabled.without(kind)
        };
        if kind == TriggerKind::Threshold {
            regs.write(INT1_CFG, if on { INT1_CFG_HIGH_EVENTS } else { 0 })?;
            // What was latched before doesn't count.
            regs.read_u8(INT1_SRC)?;
        }
        self.write_ctrl3(regs)
    }

    fn pending(&mut self, regs: &dyn Transport) -> Result<TriggerSet, SensorError> {
        let mut fired = TriggerSet::empty();
        if self.enabled.contains(TriggerKind::Threshold) && regs.read_u8(INT1_SRC)? & INT1_SRC_IA != 0 {
            fired = fired.with(TriggerKind::Threshold);
        }
        if self.enabled.contains(TriggerKind::DataReady) && regs.read_u8(STATUS_REG)? & STATUS_ZYXDA != 0 {
            fired = fired.with(TriggerKind::DataReady);
        }
        if self.watermark > 0 {
            let source = regs.read_u8(FIFO_SRC_REG)?;
            if source & FIFO_SRC_WTM != 0 {
                fired = fired.with(TriggerKind::FifoWatermark);
            }
            if source & FIFO_SRC_OVRN != 0 {
                fired = fired.with(TriggerKind::FifoFull);
            }
        }
        Ok(fired.intersect(self.enabled))
    }

    /// With the FIFO on, everything in it, in one burst; otherwise the outputs as they are.
    fn read_raw(&mut self, regs: &dyn Transport, out: &mut [u8]) -> Result<Header, SensorError> {
        let room = out.len() / FRAME;
        if room == 0 {
            return Err(SensorError::NoSpace);
        }
        let samples = if self.watermark > 0 {
            let source = regs.read_u8(FIFO_SRC_REG)?;
            let held = if source & FIFO_SRC_OVRN != 0 {
                FIFO_DEPTH
            } else {
                usize::from(source & FIFO_FTH_MASK)
            };
            held.min(room)
        } else {
            1
        };
        if samples > 0 {
            regs.read(OUT_X_L, &mut out[..samples * FRAME])?;
        }
        Ok(Header {
            part: PART_LIS3DH,
            config: [self.scale as u8, 0, 0],
            samples: samples as u16,
            length: (samples * FRAME) as u16,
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

/// Makes values of what `read_raw` gives: a frame of six bytes per sample, at the full scale the
/// header says.
pub struct Lis3dhDecoder;

pub static DECODER: Lis3dhDecoder = Lis3dhDecoder;

impl Lis3dhDecoder {
    fn open(buffer: &[u8], channel: Channel) -> Result<(Header, &[u8]), SensorError> {
        let (header, body) = Header::parse(buffer)?;
        if header.part != PART_LIS3DH || usize::from(header.config[0]) >= SCALES.len() {
            return Err(SensorError::WrongPart);
        }
        if !is_accel(channel) {
            return Err(SensorError::NotSupported);
        }
        if body.len() != usize::from(header.samples) * FRAME {
            return Err(SensorError::InvalidValue);
        }
        Ok((header, body))
    }
}

impl Decoder for Lis3dhDecoder {
    fn frame_count(&self, buffer: &[u8], channel: Channel) -> Result<usize, SensorError> {
        Ok(usize::from(Self::open(buffer, channel)?.0.samples))
    }

    fn decode(
        &self,
        buffer: &[u8],
        channel: Channel,
        cursor: &mut usize,
        out: &mut [Frame],
    ) -> Result<usize, SensorError> {
        let (header, body) = Self::open(buffer, channel)?;
        let scale = usize::from(header.config[0]);
        let count = usize::from(header.samples);
        let mut written = 0;
        for slot in out.iter_mut() {
            if *cursor >= count {
                break;
            }
            let axes = counts(&body[*cursor * FRAME..]);
            let values = match axis_of(channel) {
                Some(axis) => [
                    to_value(axes[axis], scale),
                    SensorValue::default(),
                    SensorValue::default(),
                ],
                None => axes.map(|axis| to_value(axis, scale)),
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

/// From the datasheet: a pointer only goes on if it was asked to, and with block data update the top
/// byte of an axis holds until the lower one's been read. Each `push` is a sample at its rate: into
/// the outputs, into the FIFO if that's on, and against the threshold. `int1` is its interrupt line.
pub struct Emul {
    axes: [i16; 3],
    latched: [i16; 3],
    ctrl1: u8,
    ctrl3: u8,
    ctrl4: u8,
    ctrl5: u8,
    fifo_ctrl: u8,
    int1_cfg: u8,
    int1_ths: u8,
    int1_src: u8,
    data_ready: bool,
    /// How many tries `fetch` makes wait for it, to be sure that it looks.
    ready_after: u32,
    pub torn_reads: u32,
    locked: bool,
    fifo: [[i16; 3]; FIFO_DEPTH],
    fifo_head: usize,
    fifo_len: usize,
    /// Samples the FIFO had no room for, and so lost.
    pub lost: u32,
}

impl Emul {
    pub const fn new() -> Self {
        Self {
            axes: [0; 3],
            latched: [0; 3],
            ctrl1: 0,
            ctrl3: 0,
            ctrl4: 0,
            ctrl5: 0,
            fifo_ctrl: 0,
            int1_cfg: 0,
            int1_ths: 0,
            int1_src: 0,
            data_ready: false,
            ready_after: 3,
            torn_reads: 0,
            locked: false,
            fifo: [[0; 3]; FIFO_DEPTH],
            fifo_head: 0,
            fifo_len: 0,
            lost: 0,
        }
    }

    /// As it would read at 12 bits, as counts, with a few looks at its status before it says so.
    pub fn set_counts(&mut self, axes: [i16; 3]) {
        self.push(axes);
        self.ready_after = 3;
    }

    fn fifo_mode(&self) -> u8 {
        if self.ctrl5 & CTRL5_FIFO_EN == 0 {
            FIFO_MODE_BYPASS
        } else {
            self.fifo_ctrl >> FIFO_MODE_SHIFT
        }
    }

    fn batching(&self) -> bool {
        self.fifo_mode() != FIFO_MODE_BYPASS
    }

    /// How many samples it's holding in its FIFO.
    pub fn held(&self) -> usize {
        self.fifo_len
    }

    /// A sample, as its clock would make one, in counts at 12 bits.
    pub fn push(&mut self, axes: [i16; 3]) {
        self.axes = axes.map(|axis| axis << 4);
        self.data_ready = true;
        self.ready_after = 0;
        if self.batching() {
            if self.fifo_len == FIFO_DEPTH {
                self.lost += 1;
                if self.fifo_mode() == FIFO_MODE_FIFO {
                    return;
                }
                // Streaming: the oldest goes.
                self.fifo_head = (self.fifo_head + 1) % FIFO_DEPTH;
                self.fifo_len -= 1;
            }
            self.fifo[(self.fifo_head + self.fifo_len) % FIFO_DEPTH] = self.axes;
            self.fifo_len += 1;
        }
        self.check_threshold(axes);
    }

    fn check_threshold(&mut self, axes: [i16; 3]) {
        let scale = usize::from(self.ctrl4 >> CTRL4_FS_SHIFT & 3);
        let limit = i64::from(self.int1_ths & 0x7f) * SCALES[scale].2;
        let mut source = 0;
        for (axis, count) in axes.iter().enumerate() {
            let high = 1 << (1 + 2 * axis);
            if self.int1_cfg & high != 0 && i64::from(count.unsigned_abs()) * SCALES[scale].1 > limit {
                source |= high;
            }
        }
        if source != 0 {
            self.int1_src = INT1_SRC_IA | source;
        } else if self.ctrl5 & CTRL5_LIR_INT1 == 0 {
            self.int1_src = 0;
        }
    }

    fn watermark_reached(&self) -> bool {
        self.batching() && self.fifo_len >= usize::from(self.fifo_ctrl & FIFO_FTH_MASK)
    }

    /// Its INT1 pin, active high as it is unless told otherwise.
    pub fn int1(&self) -> bool {
        (self.ctrl3 & CTRL3_I1_ZYXDA != 0 && self.data_ready)
            || (self.ctrl3 & CTRL3_I1_WTM != 0 && self.watermark_reached())
            || (self.ctrl3 & CTRL3_I1_OVERRUN != 0 && self.batching() && self.fifo_len == FIFO_DEPTH)
            || (self.ctrl3 & CTRL3_I1_IA1 != 0 && self.int1_src & INT1_SRC_IA != 0)
    }

    fn read_output(&mut self, index: usize) -> u8 {
        if index == 0 {
            if self.batching() && self.fifo_len > 0 {
                self.latched = self.fifo[self.fifo_head];
                self.locked = true;
            } else if self.ctrl4 & CTRL4_BDU != 0 {
                self.latched = self.axes;
                self.locked = true;
            }
        }
        if index % 2 == 1 && !self.locked {
            self.torn_reads += 1;
        }
        if index == 5 {
            self.locked = false;
            self.data_ready = false;
            if self.batching() && self.fifo_len > 0 {
                self.fifo_head = (self.fifo_head + 1) % FIFO_DEPTH;
                self.fifo_len -= 1;
            }
        }
        self.latched[index / 2].to_le_bytes()[index % 2]
    }
}

impl Default for Emul {
    fn default() -> Self {
        Self::new()
    }
}

impl RegisterModel for Emul {
    fn advance(&self, _pointer: u8, first_byte: u8) -> bool {
        first_byte & I2C_INCREMENT != 0
    }

    /// With the FIFO on, a burst goes round the outputs, a sample each time.
    fn next(&self, pointer: u8, increment: bool) -> u8 {
        if !increment {
            pointer
        } else if pointer & !I2C_INCREMENT == OUT_Z_H && self.batching() {
            pointer & I2C_INCREMENT | OUT_X_L
        } else {
            pointer.wrapping_add(1)
        }
    }

    fn read_register(&mut self, register: u8) -> u8 {
        match register & !I2C_INCREMENT {
            WHO_AM_I => IDENTITY,
            CTRL_REG1 => self.ctrl1,
            CTRL_REG3 => self.ctrl3,
            CTRL_REG4 => self.ctrl4,
            CTRL_REG5 => self.ctrl5,
            STATUS_REG => {
                if self.ctrl1 & 0xf0 == 0 {
                    return 0;
                }
                if self.ready_after > 0 {
                    self.ready_after -= 1;
                    return 0;
                }
                if self.data_ready { STATUS_ZYXDA } else { 0 }
            }
            offset @ OUT_X_L..=OUT_Z_H => self.read_output(usize::from(offset - OUT_X_L)),
            FIFO_CTRL_REG => self.fifo_ctrl,
            FIFO_SRC_REG => {
                let mut source = (self.fifo_len as u8) & FIFO_FTH_MASK;
                if self.watermark_reached() {
                    source |= FIFO_SRC_WTM;
                }
                if self.fifo_len == FIFO_DEPTH {
                    source |= FIFO_SRC_OVRN;
                }
                if self.fifo_len == 0 {
                    source |= FIFO_SRC_EMPTY;
                }
                source
            }
            INT1_CFG => self.int1_cfg,
            INT1_SRC => {
                let source = self.int1_src;
                // Latched, it holds until it's been read.
                self.int1_src = 0;
                source
            }
            INT1_THS => self.int1_ths,
            _ => 0,
        }
    }

    fn write_register(&mut self, register: u8, value: u8) {
        match register & !I2C_INCREMENT {
            CTRL_REG1 => self.ctrl1 = value,
            CTRL_REG3 => self.ctrl3 = value,
            CTRL_REG4 => self.ctrl4 = value,
            CTRL_REG5 => {
                self.ctrl5 = value;
                if value & CTRL5_FIFO_EN == 0 {
                    self.fifo_len = 0;
                }
            }
            FIFO_CTRL_REG => {
                self.fifo_ctrl = value;
                if value >> FIFO_MODE_SHIFT == FIFO_MODE_BYPASS {
                    self.fifo_len = 0;
                    self.fifo_head = 0;
                }
            }
            INT1_CFG => self.int1_cfg = value,
            INT1_THS => self.int1_ths = value & 0x7f,
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::SensorPart;
    use super::super::emul::{HostBus, RegisterTarget};
    use super::super::emul_spi::{SpiHost, SpiRegisterTarget};
    use super::super::read::{HEADER_LEN, newest_at};
    use super::super::transport::{I2cRegisters, OnI2c};
    use super::*;
    use std::vec::Vec;

    fn started() -> (HostBus<RegisterTarget<Emul>>, OnI2c<Lis3dh>) {
        let bus = HostBus::new(RegisterTarget::new(Emul::new(), 0x18));
        let mut part = OnI2c::new(Lis3dh::new(), 0x18);
        SensorPart::init(&mut part, &bus).unwrap();
        (bus, part)
    }

    fn regs(bus: &HostBus<RegisterTarget<Emul>>) -> I2cRegisters<'_> {
        I2cRegisters {
            bus,
            address: 0x18,
            style: Style::IncrementBit,
        }
    }

    fn decoded(buffer: &[u8]) -> Vec<Frame> {
        let mut frames = Vec::new();
        super::super::read::for_each_frame(&DECODER, buffer, Channel::AccelXyz, |frame| frames.push(frame)).unwrap();
        frames
    }

    #[test]
    fn counts_come_to_acceleration_in_every_axis_and_sign() {
        let (bus, mut part) = started();
        bus.target(|target| target.model.set_counts([1000, -1000, 1]));
        SensorPart::fetch(&mut part, &bus).unwrap();
        assert_eq!(
            SensorPart::get(&part, Channel::AccelX),
            Ok(SensorValue::micro(1000 * MICRO_MS2_PER_MG))
        );
        assert_eq!(
            SensorPart::get(&part, Channel::AccelY),
            Ok(SensorValue::micro(-1000 * MICRO_MS2_PER_MG))
        );
        assert_eq!(
            SensorPart::get(&part, Channel::AccelZ),
            Ok(SensorValue::micro(MICRO_MS2_PER_MG))
        );
    }

    #[test]
    fn a_wider_range_goes_to_the_part_and_changes_what_a_count_is() {
        let (bus, mut part) = started();
        // More than 2 g, so 4 g.
        SensorPart::set_attribute(
            &mut part,
            &bus,
            Channel::AccelX,
            Attribute::FullScale,
            SensorValue::micro(30_000_000),
        )
        .unwrap();
        assert_eq!(
            bus.target(|target| target.model.ctrl4) & (3 << CTRL4_FS_SHIFT),
            1 << CTRL4_FS_SHIFT
        );
        bus.target(|target| target.model.set_counts([100, 0, 0]));
        SensorPart::fetch(&mut part, &bus).unwrap();
        assert_eq!(
            SensorPart::get(&part, Channel::AccelX),
            Ok(SensorValue::micro(200 * MICRO_MS2_PER_MG))
        );
        assert_eq!(
            SensorPart::set_attribute(
                &mut part,
                &bus,
                Channel::AccelX,
                Attribute::FullScale,
                SensorValue::whole(1000)
            ),
            Err(SensorError::InvalidValue)
        );
    }

    #[test]
    fn a_sample_is_not_read_before_it_says_it_has_one_nor_without_moving_its_pointer() {
        let (bus, mut part) = started();
        bus.target(|target| target.model.set_counts([1, 2, 3]));
        SensorPart::fetch(&mut part, &bus).unwrap();
        // That there was no tear shows block data update was asked for, and that all six came in one go.
        assert_eq!(bus.target(|target| target.model.torn_reads), 0);
        assert_eq!(
            SensorPart::get(&part, Channel::AccelZ),
            Ok(SensorValue::micro(3 * MICRO_MS2_PER_MG))
        );
        // None left.
        assert_eq!(SensorPart::fetch(&mut part, &bus), Err(SensorError::Device));
    }

    #[test]
    fn it_has_to_be_what_it_says() {
        let bus = HostBus::new(RegisterTarget::new(Emul::new(), 0x19));
        assert_eq!(
            SensorPart::init(&mut OnI2c::new(Lis3dh::new(), 0x18), &bus),
            Err(SensorError::Bus(crate::i2c::I2cError::AddressNack))
        );
    }

    #[test]
    fn a_fifo_read_is_every_sample_in_order_a_period_apart() {
        let (bus, mut part) = started();
        let regs = regs(&bus);
        part.part
            .set_attribute(
                &regs,
                Channel::AccelXyz,
                Attribute::FifoWatermark,
                SensorValue::whole(8),
            )
            .unwrap();
        for at in 0..10i16 {
            bus.target(|target| target.model.push([at, -at, 100 + at]));
        }
        assert_eq!(bus.target(|target| target.model.held()), 10);
        let mut buffer = [0; HEADER_LEN + FIFO_DEPTH * FRAME];
        let length =
            super::super::read::encode(&mut part.part, &regs, &mut buffer, Some(1_000_000_000), 2_000_000_000).unwrap();
        assert_eq!(length, HEADER_LEN + 10 * FRAME);
        assert_eq!(
            bus.target(|target| target.model.held()),
            0,
            "all of it, in the one read"
        );
        let frames = decoded(&buffer[..length]);
        assert_eq!(frames.len(), 10);
        let period = 10_000_000;
        // The interrupt was at 8 of them, so the tenth came two periods later.
        let newest = newest_at(Some(1_000_000_000), 0, 10, 8, period);
        assert_eq!(newest, 1_020_000_000);
        for (at, frame) in frames.iter().enumerate() {
            let at = at as i64;
            assert_eq!(frame.values[0], SensorValue::micro(at * MICRO_MS2_PER_MG));
            assert_eq!(frame.values[1], SensorValue::micro(-at * MICRO_MS2_PER_MG));
            assert_eq!(frame.values[2], SensorValue::micro((100 + at) * MICRO_MS2_PER_MG));
            assert_eq!(frame.timestamp_ns, newest - (9 - at as u64) * u64::from(period));
        }
        assert_eq!(bus.target(|target| target.model.torn_reads), 0);
    }

    #[test]
    fn a_full_fifo_says_so_and_keeps_the_newest() {
        let (bus, mut part) = started();
        let regs = regs(&bus);
        part.part
            .set_attribute(
                &regs,
                Channel::AccelXyz,
                Attribute::FifoWatermark,
                SensorValue::whole(16),
            )
            .unwrap();
        part.part.enable_trigger(&regs, TriggerKind::FifoFull, true).unwrap();
        for at in 0..40i16 {
            bus.target(|target| target.model.push([at, 0, 0]));
        }
        assert!(bus.target(|target| target.model.int1()));
        assert!(part.part.pending(&regs).unwrap().contains(TriggerKind::FifoFull));
        let mut buffer = [0; HEADER_LEN + FIFO_DEPTH * FRAME];
        let length = super::super::read::encode(&mut part.part, &regs, &mut buffer, None, 5).unwrap();
        let frames = decoded(&buffer[..length]);
        assert_eq!(frames.len(), FIFO_DEPTH);
        assert_eq!(frames[0].values[0], SensorValue::micro(8 * MICRO_MS2_PER_MG));
        assert_eq!(frames[31].values[0], SensorValue::micro(39 * MICRO_MS2_PER_MG));
        assert_eq!(frames[31].timestamp_ns, 5, "with no interrupt to go by, as of now");
        assert_eq!(bus.target(|target| target.model.lost), 8);
    }

    #[test]
    fn a_read_into_too_little_takes_what_fits_and_leaves_the_rest() {
        let (bus, mut part) = started();
        let regs = regs(&bus);
        part.part
            .set_attribute(
                &regs,
                Channel::AccelXyz,
                Attribute::FifoWatermark,
                SensorValue::whole(4),
            )
            .unwrap();
        for at in 0..5i16 {
            bus.target(|target| target.model.push([at, 0, 0]));
        }
        let mut small = [0; HEADER_LEN + 3 * FRAME + 2];
        let length = super::super::read::encode(&mut part.part, &regs, &mut small, None, 0).unwrap();
        assert_eq!(decoded(&small[..length]).len(), 3);
        assert_eq!(bus.target(|target| target.model.held()), 2);
        assert_eq!(
            super::super::read::encode(&mut part.part, &regs, &mut [0; HEADER_LEN + 5], None, 0),
            Err(SensorError::NoSpace)
        );
    }

    #[test]
    fn the_line_comes_up_at_the_watermark_and_goes_down_once_read() {
        let (bus, mut part) = started();
        let regs = regs(&bus);
        assert_eq!(
            part.part.enable_trigger(&regs, TriggerKind::FifoWatermark, true),
            Err(SensorError::InvalidValue),
            "no FIFO, no watermark"
        );
        part.part
            .set_attribute(
                &regs,
                Channel::AccelXyz,
                Attribute::FifoWatermark,
                SensorValue::whole(4),
            )
            .unwrap();
        part.part
            .enable_trigger(&regs, TriggerKind::FifoWatermark, true)
            .unwrap();
        for _ in 0..3 {
            bus.target(|target| target.model.push([1, 1, 1]));
            assert!(!bus.target(|target| target.model.int1()));
        }
        bus.target(|target| target.model.push([1, 1, 1]));
        assert!(bus.target(|target| target.model.int1()));
        assert_eq!(
            part.part.pending(&regs),
            Ok(TriggerSet::empty().with(TriggerKind::FifoWatermark))
        );
        let mut buffer = [0; HEADER_LEN + FIFO_DEPTH * FRAME];
        super::super::read::encode(&mut part.part, &regs, &mut buffer, None, 0).unwrap();
        assert!(!bus.target(|target| target.model.int1()));
    }

    #[test]
    fn data_ready_raises_the_line_until_the_data_is_read() {
        let (bus, mut part) = started();
        let regs = regs(&bus);
        part.part.enable_trigger(&regs, TriggerKind::DataReady, true).unwrap();
        assert!(!bus.target(|target| target.model.int1()));
        bus.target(|target| target.model.push([5, 6, 7]));
        assert!(bus.target(|target| target.model.int1()));
        assert_eq!(
            part.part.pending(&regs),
            Ok(TriggerSet::empty().with(TriggerKind::DataReady))
        );
        RegisterPart::fetch(&mut part.part, &regs).unwrap();
        assert!(!bus.target(|target| target.model.int1()));
        part.part.enable_trigger(&regs, TriggerKind::DataReady, false).unwrap();
        bus.target(|target| target.model.push([5, 6, 7]));
        assert!(!bus.target(|target| target.model.int1()), "turned off");
    }

    #[test]
    fn a_threshold_is_latched_until_asked_about_and_only_counts_above_it() {
        let (bus, mut part) = started();
        let regs = regs(&bus);
        // 1 g, in 16 mg steps at 2 g: 62 steps, which is 992 mg.
        part.part
            .set_attribute(
                &regs,
                Channel::AccelXyz,
                Attribute::UpperThreshold,
                SensorValue::micro(1000 * MICRO_MS2_PER_MG),
            )
            .unwrap();
        assert_eq!(bus.target(|target| target.model.int1_ths), 62);
        assert_eq!(
            part.part
                .get_attribute(&regs, Channel::AccelX, Attribute::UpperThreshold),
            Ok(SensorValue::micro(992 * MICRO_MS2_PER_MG))
        );
        part.part.enable_trigger(&regs, TriggerKind::Threshold, true).unwrap();
        bus.target(|target| target.model.push([990, -500, 0]));
        assert!(!bus.target(|target| target.model.int1()));
        // Either way: it's the size that counts.
        bus.target(|target| target.model.push([0, -993, 0]));
        assert!(bus.target(|target| target.model.int1()));
        // Back under, and it's still up, as it's latched.
        bus.target(|target| target.model.push([0, 0, 0]));
        assert!(bus.target(|target| target.model.int1()));
        assert_eq!(
            part.part.pending(&regs),
            Ok(TriggerSet::empty().with(TriggerKind::Threshold))
        );
        assert!(!bus.target(|target| target.model.int1()), "asking cleared it");
        assert_eq!(part.part.pending(&regs), Ok(TriggerSet::empty()));
        assert_eq!(
            part.part.set_attribute(
                &regs,
                Channel::AccelX,
                Attribute::UpperThreshold,
                SensorValue::whole(100)
            ),
            Err(SensorError::InvalidValue)
        );
    }

    #[test]
    fn a_decoder_refuses_what_is_not_its_own_or_is_cut_short() {
        let (bus, mut part) = started();
        let regs = regs(&bus);
        bus.target(|target| target.model.push([1, 2, 3]));
        let mut buffer = [0; HEADER_LEN + FRAME];
        let length = super::super::read::encode(&mut part.part, &regs, &mut buffer, None, 0).unwrap();
        assert_eq!(DECODER.frame_count(&buffer[..length], Channel::AccelXyz), Ok(1));
        assert_eq!(
            DECODER.frame_count(&buffer[..length], Channel::GyroXyz),
            Err(SensorError::NotSupported)
        );
        let mut one = [Frame::default(); 1];
        let mut cursor = 0;
        DECODER.decode(&buffer, Channel::AccelY, &mut cursor, &mut one).unwrap();
        assert_eq!(one[0].values[0], SensorValue::micro(2 * MICRO_MS2_PER_MG));
        assert_eq!(DECODER.decode(&buffer, Channel::AccelY, &mut cursor, &mut one), Ok(0));
        buffer[0] = super::super::read::PART_LSM6DSO;
        assert_eq!(
            DECODER.frame_count(&buffer, Channel::AccelXyz),
            Err(SensorError::WrongPart)
        );
        assert_eq!(
            DECODER.frame_count(&buffer[..length - 1], Channel::AccelXyz),
            Err(SensorError::InvalidValue)
        );
    }

    #[test]
    fn a_rate_goes_to_the_part_and_sets_the_period() {
        let (bus, mut part) = started();
        let regs = regs(&bus);
        part.part
            .set_attribute(
                &regs,
                Channel::AccelXyz,
                Attribute::SamplingFrequency,
                SensorValue::whole(150),
            )
            .unwrap();
        assert_eq!(bus.target(|target| target.model.ctrl1) >> CTRL1_ODR_SHIFT, 6);
        assert_eq!(part.part.period_ns(), 5_000_000);
    }

    #[test]
    fn on_spi_it_is_the_same_part() {
        let bus = SpiHost::new(SpiRegisterTarget::new(Emul::new(), Style::IncrementBit));
        let regs = bus.registers(Style::IncrementBit);
        let mut part = Lis3dh::new();
        RegisterPart::init(&mut part, &regs).unwrap();
        part.set_attribute(
            &regs,
            Channel::AccelXyz,
            Attribute::FifoWatermark,
            SensorValue::whole(4),
        )
        .unwrap();
        for at in 0..6i16 {
            bus.target(|target| target.model.push([at, 2 * at, 3 * at]));
        }
        let mut buffer = [0; HEADER_LEN + FIFO_DEPTH * FRAME];
        let length = super::super::read::encode(&mut part, &regs, &mut buffer, None, 0).unwrap();
        let frames = decoded(&buffer[..length]);
        assert_eq!(frames.len(), 6);
        assert_eq!(frames[5].values[2], SensorValue::micro(15 * MICRO_MS2_PER_MG));
        assert_eq!(bus.target(|target| target.model.torn_reads), 0);
        assert_eq!(bus.violations(), 0);
    }
}
