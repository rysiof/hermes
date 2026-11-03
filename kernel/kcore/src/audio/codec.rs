//! Volume and mute, as Zephyr's audio codec class has them: properties set per channel, which take effect
//! together on `apply`. Neither QEMU device here has a codec to send them to, as virtio's sound device has
//! no controls in QEMU, so this is a codec in software: a gain on each channel of the samples on their way
//! to the device, or from it. Volume is in half decibels, as many codecs' registers are, from 0 dB down.

use super::Format;
use crate::dsp::Q15;
use crate::dsp::mix::gain_from_db;

/// The most channels a gain is kept for. Past that, a channel gets the last one's.
pub const MAX_CHANNELS: usize = 8;

/// The quietest a volume goes, -127 dB, below which it's as good as muted.
pub const MIN_VOLUME: i16 = -254;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Property {
    /// In half decibels, from `MIN_VOLUME` to 0.
    OutputVolume(i16),
    OutputMute(bool),
    InputVolume(i16),
    InputMute(bool),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Channel {
    FrontLeft,
    FrontRight,
    /// Every channel.
    All,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CodecError {
    /// A volume outside its range.
    OutOfRange,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Setting {
    volume: i16,
    muted: bool,
}

const UNITY: Setting = Setting {
    volume: 0,
    muted: false,
};

/// Each way's settings, as set and as applied.
pub struct SoftCodec {
    /// Output, then input.
    pending: [[Setting; MAX_CHANNELS]; 2],
    gains: [[Q15; MAX_CHANNELS]; 2],
}

impl SoftCodec {
    pub const fn new() -> Self {
        Self {
            pending: [[UNITY; MAX_CHANNELS]; 2],
            gains: [[Q15::MAX; MAX_CHANNELS]; 2],
        }
    }

    /// Takes effect at `apply_properties`.
    pub fn set_property(&mut self, property: Property, channel: Channel) -> Result<(), CodecError> {
        let (way, change): (usize, &dyn Fn(&mut Setting)) = match property {
            Property::OutputVolume(v) | Property::InputVolume(v) if !(MIN_VOLUME..=0).contains(&v) => {
                return Err(CodecError::OutOfRange);
            }
            Property::OutputVolume(v) => (0, &move |s: &mut Setting| s.volume = v),
            Property::InputVolume(v) => (1, &move |s: &mut Setting| s.volume = v),
            Property::OutputMute(m) => (0, &move |s: &mut Setting| s.muted = m),
            Property::InputMute(m) => (1, &move |s: &mut Setting| s.muted = m),
        };
        let settings = &mut self.pending[way];
        match channel {
            Channel::FrontLeft => change(&mut settings[0]),
            Channel::FrontRight => change(&mut settings[1]),
            Channel::All => settings.iter_mut().for_each(change),
        }
        Ok(())
    }

    pub fn apply_properties(&mut self) {
        for (gains, settings) in self.gains.iter_mut().zip(&self.pending) {
            for (gain, setting) in gains.iter_mut().zip(settings) {
                *gain = if setting.muted {
                    Q15::ZERO
                } else if setting.volume == 0 {
                    Q15::MAX
                } else {
                    gain_from_db(f64::from(setting.volume) / 2.0)
                };
            }
        }
    }

    /// The gain applied now to a channel, one way.
    pub fn gain(&self, output: bool, channel: usize) -> Q15 {
        self.gains[usize::from(!output)][channel.min(MAX_CHANNELS - 1)]
    }

    /// Whether every channel is as it came, so that there's nothing to do.
    pub fn is_unity(&self, output: bool) -> bool {
        self.gains[usize::from(!output)].iter().all(|&g| g == Q15::MAX)
    }

    /// Applies the gains to interleaved samples in little-endian bytes, as they go to a device or come from
    /// one. `first` is which sample of the block `bytes` starts at, for a block done a piece at a time.
    pub fn process(&self, output: bool, format: Format, channels: u8, first: usize, bytes: &mut [u8]) {
        match format {
            Format::S16 => self.process_s16_from(output, channels, first, bytes),
            Format::S32 => self.process_s32_from(output, channels, first, bytes),
        }
    }

    pub fn process_s16(&self, output: bool, channels: u8, bytes: &mut [u8]) {
        self.process_s16_from(output, channels, 0, bytes);
    }

    pub fn process_s32(&self, output: bool, channels: u8, bytes: &mut [u8]) {
        self.process_s32_from(output, channels, 0, bytes);
    }

    fn process_s16_from(&self, output: bool, channels: u8, first: usize, bytes: &mut [u8]) {
        if self.is_unity(output) || channels == 0 {
            return;
        }
        for (index, sample) in bytes.as_chunks_mut::<2>().0.iter_mut().enumerate() {
            let gain = self.gain(output, (first + index) % usize::from(channels));
            let scaled = gain.scale(i16::from_le_bytes(*sample));
            sample.copy_from_slice(&scaled.to_le_bytes());
        }
    }

    fn process_s32_from(&self, output: bool, channels: u8, first: usize, bytes: &mut [u8]) {
        if self.is_unity(output) || channels == 0 {
            return;
        }
        for (index, sample) in bytes.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let gain = self.gain(output, (first + index) % usize::from(channels)).to_q31();
            let value = crate::dsp::Q31(i32::from_le_bytes(*sample));
            sample.copy_from_slice(&(value * gain).0.to_le_bytes());
        }
    }
}

impl Default for SoftCodec {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn samples(values: &[i16]) -> std::vec::Vec<u8> {
        values.iter().flat_map(|v| v.to_le_bytes()).collect()
    }

    #[test]
    fn nothing_changes_until_applied() {
        let mut codec = SoftCodec::new();
        codec.set_property(Property::OutputMute(true), Channel::All).unwrap();
        let mut bytes = samples(&[1000, -1000]);
        codec.process_s16(true, 2, &mut bytes);
        assert_eq!(bytes, samples(&[1000, -1000]));
        codec.apply_properties();
        codec.process_s16(true, 2, &mut bytes);
        assert_eq!(bytes, samples(&[0, 0]));
    }

    #[test]
    fn volume_is_per_channel_and_per_direction() {
        let mut codec = SoftCodec::new();
        // -6 dB is 12 half decibels, and a factor of 0.501.
        codec
            .set_property(Property::OutputVolume(-12), Channel::FrontRight)
            .unwrap();
        codec
            .set_property(Property::InputMute(true), Channel::FrontLeft)
            .unwrap();
        codec.apply_properties();
        let mut bytes = samples(&[10000, 10000, 10000, 10000]);
        codec.process_s16(true, 2, &mut bytes);
        assert_eq!(bytes, samples(&[10000, 5012, 10000, 5012]));
        let mut bytes = samples(&[10000, 10000]);
        codec.process_s16(false, 2, &mut bytes);
        assert_eq!(bytes, samples(&[0, 10000]));
        assert!(!codec.is_unity(true));
        let mut wide: std::vec::Vec<u8> = [1 << 30, 1 << 30].iter().flat_map(|v: &i32| v.to_le_bytes()).collect();
        codec.process_s32(true, 2, &mut wide);
        let right = i32::from_le_bytes(wide[4..8].try_into().unwrap());
        assert!((f64::from(right) / f64::from(1 << 30) - 0.501_187).abs() < 1e-4);
    }

    #[test]
    fn volumes_out_of_range_are_refused() {
        let mut codec = SoftCodec::new();
        assert_eq!(
            codec.set_property(Property::OutputVolume(1), Channel::All),
            Err(CodecError::OutOfRange)
        );
        assert_eq!(
            codec.set_property(Property::InputVolume(MIN_VOLUME - 1), Channel::All),
            Err(CodecError::OutOfRange)
        );
        codec
            .set_property(Property::OutputVolume(MIN_VOLUME), Channel::All)
            .unwrap();
        codec.apply_properties();
        assert_eq!(codec.gain(true, 0), Q15(0));
    }
}
