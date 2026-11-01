//! Digital to analog converters, as Zephyr's class has them. QEMU has none that do anything, so there's
//! only the emulator here, which remembers what it was told. It's *model*, and only for what's above a DAC.

/// Why a DAC request failed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DacError {
    InvalidChannel,
    /// A resolution it can't do, or a channel used at one it wasn't set up for.
    NotSupported,
    /// A value that doesn't fit in the resolution it's at.
    OutOfRange,
    /// A channel that wasn't set up.
    NotSetUp,
}

/// A DAC. A device of this class has `&'static dyn Dac` as its `api`.
pub trait Dac: Sync {
    fn channel_setup(&self, channel: u8, resolution: u8) -> Result<(), DacError>;
    fn write_value(&self, channel: u8, value: u32) -> Result<(), DacError>;
}

pub struct Emul<const N: usize> {
    max_resolution: u8,
    resolutions: [u8; N],
    values: [u32; N],
    writes: u32,
}

impl<const N: usize> Emul<N> {
    pub const fn new(max_resolution: u8) -> Self {
        Self {
            max_resolution,
            resolutions: [0; N],
            values: [0; N],
            writes: 0,
        }
    }

    pub fn channel_setup(&mut self, channel: u8, resolution: u8) -> Result<(), DacError> {
        if resolution == 0 || resolution > self.max_resolution {
            return Err(DacError::NotSupported);
        }
        *self
            .resolutions
            .get_mut(usize::from(channel))
            .ok_or(DacError::InvalidChannel)? = resolution;
        Ok(())
    }

    pub fn write_value(&mut self, channel: u8, value: u32) -> Result<(), DacError> {
        let resolution = *self
            .resolutions
            .get(usize::from(channel))
            .ok_or(DacError::InvalidChannel)?;
        if resolution == 0 {
            return Err(DacError::NotSetUp);
        }
        if u64::from(value) >= 1u64 << resolution {
            return Err(DacError::OutOfRange);
        }
        self.values[usize::from(channel)] = value;
        self.writes += 1;
        Ok(())
    }

    /// What's on the output now, for a test or an emulated ADC on the other end.
    pub fn output(&self, channel: u8) -> Option<u32> {
        self.values.get(usize::from(channel)).copied()
    }

    pub fn writes(&self) -> u32 {
        self.writes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_channel_set_up_takes_a_value_and_only_one_that_fits() {
        let mut dac = Emul::<2>::new(12);
        assert_eq!(dac.write_value(0, 1), Err(DacError::NotSetUp));
        assert_eq!(dac.channel_setup(0, 13), Err(DacError::NotSupported));
        assert_eq!(dac.channel_setup(0, 0), Err(DacError::NotSupported));
        assert_eq!(dac.channel_setup(2, 12), Err(DacError::InvalidChannel));
        assert_eq!(dac.write_value(2, 1), Err(DacError::InvalidChannel));
        dac.channel_setup(0, 8).unwrap();
        assert_eq!(dac.write_value(0, 256), Err(DacError::OutOfRange));
        assert_eq!(dac.output(0), Some(0));
        dac.write_value(0, 255).unwrap();
        assert_eq!(dac.output(0), Some(255));
        assert_eq!(dac.writes(), 1);
        assert_eq!(dac.output(1), Some(0));
    }
}
