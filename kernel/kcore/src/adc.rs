//! Analog to digital converters, as Zephyr's class has them: a channel's set up once, and a read takes a
//! sequence of channels into a buffer, lowest channel first. The hardware side of each is below.
//!
//! The emulator is Zephyr's `adc_emul`: a test says what's on each input, in millivolts. So what it reads
//! shows the arithmetic and the class, and nothing about a converter.

/// Why an ADC request failed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum AdcError {
    /// A channel it doesn't have, or one not set up.
    InvalidChannel,
    /// A gain, reference or resolution it can't do.
    NotSupported,
    /// The buffer's too small for all of that sequence.
    BufferTooSmall,
    /// Somebody else has it, and this caller can't wait.
    Busy,
    /// The hardware isn't answering.
    Device,
}

/// What a channel multiplies its input by before converting, as a ratio.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Gain {
    pub numerator: u16,
    pub denominator: u16,
}

impl Gain {
    pub const fn new(numerator: u16, denominator: u16) -> Self {
        Self { numerator, denominator }
    }

    pub const ONE: Self = Self::new(1, 1);
    pub const ONE_HALF: Self = Self::new(1, 2);
    pub const TWO: Self = Self::new(2, 1);
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Reference {
    /// The part's own, of whatever `Adc::reference_mv` says.
    Internal,
    /// Its supply.
    Vdd,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ChannelConfig {
    pub channel: u8,
    pub gain: Gain,
    pub reference: Reference,
}

/// One read: all of `channels`, with bit `n` for channel `n`.
pub struct Sequence<'a> {
    pub channels: u32,
    /// Bits in a result, right aligned.
    pub resolution: u8,
    /// Two to this many samples are averaged for each result.
    pub oversampling: u8,
    pub buffer: &'a mut [u16],
}

/// An ADC. A device of this class has `&'static dyn Adc` as its `api`.
pub trait Adc: Sync {
    /// How many channels there can be. Not all may do something.
    fn channel_count(&self) -> u8;
    fn reference_mv(&self) -> u32;
    fn channel_setup(&self, config: &ChannelConfig) -> Result<(), AdcError>;
    fn read(&self, sequence: &mut Sequence) -> Result<(), AdcError>;
}

/// What a result of this resolution means at this reference and gain, in millivolts. What's converted
/// is the input after gain, so what's reached goes back up by the same ratio.
pub const fn raw_to_millivolts(raw: u32, reference_mv: u32, gain: Gain, resolution: u8) -> u32 {
    let scaled = raw as u64 * reference_mv as u64 * gain.denominator as u64;
    ((scaled / (gain.numerator as u64)) >> resolution) as u32
}

/// How much buffer a sequence needs, in results.
pub const fn results_in(channels: u32) -> usize {
    channels.count_ones() as usize
}

/// Up to `MAX_CHANNELS` inputs with voltages set by a test.
pub struct Emul<const N: usize> {
    reference_mv: u32,
    inputs: [u32; N],
    configs: [Option<ChannelConfig>; N],
    vdd_mv: u32,
    max_resolution: u8,
    reads: u32,
    /// What's added to successive samples, so that oversampling has something to average.
    noise: u32,
}

impl<const N: usize> Emul<N> {
    pub const fn new(reference_mv: u32, vdd_mv: u32, max_resolution: u8) -> Self {
        Self {
            reference_mv,
            inputs: [0; N],
            configs: [None; N],
            vdd_mv,
            max_resolution,
            reads: 0,
            noise: 0,
        }
    }

    pub fn set_input(&mut self, channel: u8, millivolts: u32) -> Result<(), AdcError> {
        *self
            .inputs
            .get_mut(usize::from(channel))
            .ok_or(AdcError::InvalidChannel)? = millivolts;
        Ok(())
    }

    pub fn set_noise(&mut self, millivolts: u32) {
        self.noise = millivolts;
    }

    pub fn reads(&self) -> u32 {
        self.reads
    }

    pub fn reference_mv(&self) -> u32 {
        self.reference_mv
    }

    pub fn channel_setup(&mut self, config: &ChannelConfig) -> Result<(), AdcError> {
        if config.gain.numerator == 0 || config.gain.denominator == 0 {
            return Err(AdcError::NotSupported);
        }
        *self
            .configs
            .get_mut(usize::from(config.channel))
            .ok_or(AdcError::InvalidChannel)? = Some(*config);
        Ok(())
    }

    fn convert(&self, config: &ChannelConfig, resolution: u8, sample: u32) -> u16 {
        let reference = match config.reference {
            Reference::Internal => self.reference_mv,
            Reference::Vdd => self.vdd_mv,
        };
        let gained = u64::from(self.inputs[usize::from(config.channel)] + sample * self.noise)
            * u64::from(config.gain.numerator)
            / u64::from(config.gain.denominator);
        let full_scale = (1u64 << resolution) - 1;
        (gained * (1u64 << resolution) / u64::from(reference)).min(full_scale) as u16
    }

    pub fn read(&mut self, sequence: &mut Sequence) -> Result<(), AdcError> {
        if sequence.resolution == 0 || sequence.resolution > self.max_resolution {
            return Err(AdcError::NotSupported);
        }
        let needed = results_in(sequence.channels);
        if needed == 0 || u32::BITS as usize - sequence.channels.leading_zeros() as usize > N {
            return Err(AdcError::InvalidChannel);
        }
        if sequence.buffer.len() < needed {
            return Err(AdcError::BufferTooSmall);
        }
        let mut out = 0;
        for channel in 0..N {
            if sequence.channels & 1 << channel == 0 {
                continue;
            }
            let config = self.configs[channel].ok_or(AdcError::InvalidChannel)?;
            let samples = 1u32 << sequence.oversampling;
            let total: u32 = (0..samples)
                .map(|sample| u32::from(self.convert(&config, sequence.resolution, sample)))
                .sum();
            sequence.buffer[out] = (total >> sequence.oversampling) as u16;
            out += 1;
        }
        self.reads += 1;
        Ok(())
    }
}

/// Xilinx's XADC on the Zynq, through its PS interface: a command FIFO and a data FIFO. A read's answer
/// comes back only as the next command goes in, so each takes a NOP after it. It's 12 bits, left
/// justified in 16, against 1.25 V, with channels of temperature, supplies and two external inputs.
pub mod xadc {
    use super::{AdcError, ChannelConfig, Gain, Reference, Sequence, results_in};
    use crate::regs::Regs;

    const CFG: usize = 0x00;
    const INT_MASK: usize = 0x08;
    const MSTS: usize = 0x0c;
    const CMDFIFO: usize = 0x10;
    const RDFIFO: usize = 0x14;
    const MCTL: usize = 0x18;

    const CFG_ENABLE: u32 = 1 << 31;
    const MSTS_DFIFO_EMPTY: u32 = 1 << 8;
    const MSTS_CFIFO_EMPTY: u32 = 1 << 10;
    const CMD_NOP: u32 = 0;
    const CMD_READ: u32 = 1;
    const CMD_SHIFT: u32 = 26;
    const ADDRESS_SHIFT: u32 = 16;
    const POLLS: u32 = 100_000;
    /// What's there, by which registers hold each: temperature to VCCBRAM, then the auxiliary inputs.
    pub const CHANNELS: u32 = 0xffff_007f;
    pub const REFERENCE_MV: u32 = 1250;
    const RESOLUTION: u8 = 12;
    const MAX_OVERSAMPLING: u8 = 0;
    const NATIVE_BITS: u8 = 16;

    pub struct Xadc<R> {
        regs: R,
        configured: u32,
    }

    impl<R: Regs> Xadc<R> {
        pub const fn new(regs: R) -> Self {
            Self { regs, configured: 0 }
        }

        /// Out of reset, with nothing asked to interrupt: its FIFOs are read by polling.
        pub fn init(&mut self) -> Result<(), AdcError> {
            self.regs.write(MCTL, 0);
            self.regs.write(CFG, CFG_ENABLE);
            self.regs.write(INT_MASK, u32::MAX);
            while self.regs.read(MSTS) & MSTS_DFIFO_EMPTY == 0 {
                self.regs.read(RDFIFO);
            }
            Ok(())
        }

        fn command(&mut self, kind: u32, register: u32) -> Result<(), AdcError> {
            if !(0..POLLS).any(|_| self.regs.read(MSTS) & MSTS_CFIFO_EMPTY != 0) {
                return Err(AdcError::Device);
            }
            self.regs.write(CMDFIFO, kind << CMD_SHIFT | register << ADDRESS_SHIFT);
            Ok(())
        }

        /// The native 16 bits of one of its registers.
        pub fn read_register(&mut self, register: u32) -> Result<u16, AdcError> {
            self.command(CMD_READ, register)?;
            // What came out because of the read is what the last command got. This gets the answer out.
            self.command(CMD_NOP, 0)?;
            if !(0..POLLS).any(|_| self.regs.read(MSTS) & MSTS_DFIFO_EMPTY == 0) {
                return Err(AdcError::Device);
            }
            self.regs.read(RDFIFO);
            if !(0..POLLS).any(|_| self.regs.read(MSTS) & MSTS_DFIFO_EMPTY == 0) {
                return Err(AdcError::Device);
            }
            Ok(self.regs.read(RDFIFO) as u16)
        }

        pub fn channel_setup(&mut self, config: &ChannelConfig) -> Result<(), AdcError> {
            if u32::from(config.channel) >= u32::BITS || CHANNELS & 1 << config.channel == 0 {
                return Err(AdcError::InvalidChannel);
            }
            if config.gain != Gain::ONE || config.reference != Reference::Internal {
                return Err(AdcError::NotSupported);
            }
            self.configured |= 1 << config.channel;
            Ok(())
        }

        pub fn read(&mut self, sequence: &mut Sequence) -> Result<(), AdcError> {
            if sequence.resolution == 0 || sequence.resolution > RESOLUTION || sequence.oversampling > MAX_OVERSAMPLING
            {
                return Err(AdcError::NotSupported);
            }
            if sequence.channels == 0 || sequence.channels & !self.configured != 0 {
                return Err(AdcError::InvalidChannel);
            }
            if sequence.buffer.len() < results_in(sequence.channels) {
                return Err(AdcError::BufferTooSmall);
            }
            let mut out = 0;
            for channel in 0..u32::BITS {
                if sequence.channels & 1 << channel != 0 {
                    let native = self.read_register(channel)?;
                    sequence.buffer[out] = native >> (NATIVE_BITS - sequence.resolution);
                    out += 1;
                }
            }
            Ok(())
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        const MCTL_RESET: u32 = 1 << 4;

        /// As the manual has it, and QEMU: a command's answer doesn't come out until the next is in.
        struct Chip {
            in_reset: bool,
            registers: [u16; 64],
            fifo: [u16; 15],
            fifo_len: usize,
            previous: u16,
            ignored_commands: u32,
        }

        impl Chip {
            fn new() -> Self {
                Self {
                    in_reset: true,
                    registers: [0; 64],
                    fifo: [0; 15],
                    fifo_len: 0,
                    previous: 0xdead,
                    ignored_commands: 0,
                }
            }
        }

        impl Regs for Chip {
            fn read(&mut self, offset: usize) -> u32 {
                match offset {
                    MSTS => MSTS_CFIFO_EMPTY | if self.fifo_len == 0 { MSTS_DFIFO_EMPTY } else { 0 },
                    RDFIFO => {
                        let value = self.fifo[0];
                        self.fifo.copy_within(1.., 0);
                        self.fifo_len = self.fifo_len.saturating_sub(1);
                        u32::from(value)
                    }
                    _ => 0,
                }
            }

            fn write(&mut self, offset: usize, value: u32) {
                match offset {
                    MCTL => self.in_reset = value & MCTL_RESET != 0,
                    CMDFIFO if self.in_reset => self.ignored_commands += 1,
                    CMDFIFO => {
                        let next = if value >> CMD_SHIFT == CMD_READ {
                            self.registers[(value >> ADDRESS_SHIFT) as usize & 0x3f]
                        } else {
                            0
                        };
                        self.fifo[self.fifo_len] = self.previous;
                        self.fifo_len += 1;
                        self.previous = next;
                    }
                    _ => {}
                }
            }
        }

        fn ready() -> Xadc<Chip> {
            let mut xadc = Xadc::new(Chip::new());
            xadc.init().unwrap();
            for channel in [0, 3, 16] {
                let config = ChannelConfig {
                    channel,
                    gain: Gain::ONE,
                    reference: Reference::Internal,
                };
                xadc.channel_setup(&config).unwrap();
            }
            xadc
        }

        #[test]
        fn a_read_gets_its_own_answer_and_not_the_last_ones() {
            let mut xadc = ready();
            xadc.regs.registers[3] = 0x1230;
            xadc.regs.registers[0] = 0x4560;
            assert_eq!(xadc.read_register(3), Ok(0x1230));
            assert_eq!(xadc.read_register(0), Ok(0x4560));
            assert_eq!(xadc.regs.ignored_commands, 0);
        }

        #[test]
        fn a_sequence_goes_lowest_channel_first_scaled_to_its_resolution() {
            let mut xadc = ready();
            xadc.regs.registers[0] = 0xfff0;
            xadc.regs.registers[3] = 0x8000;
            xadc.regs.registers[16] = 0x0010;
            let mut out = [0; 3];
            let mut sequence = Sequence {
                channels: 1 | 1 << 3 | 1 << 16,
                resolution: 12,
                oversampling: 0,
                buffer: &mut out,
            };
            xadc.read(&mut sequence).unwrap();
            assert_eq!(out, [0xfff, 0x800, 0x001]);
            let mut sequence = Sequence {
                channels: 1 << 3,
                resolution: 8,
                oversampling: 0,
                buffer: &mut out,
            };
            xadc.read(&mut sequence).unwrap();
            assert_eq!(out[0], 0x80);
        }

        #[test]
        fn it_refuses_what_it_cannot_do() {
            let mut xadc = ready();
            let config = |channel, gain, reference| ChannelConfig {
                channel,
                gain,
                reference,
            };
            assert_eq!(
                xadc.channel_setup(&config(7, Gain::ONE, Reference::Internal)),
                Err(AdcError::InvalidChannel)
            );
            assert_eq!(
                xadc.channel_setup(&config(40, Gain::ONE, Reference::Internal)),
                Err(AdcError::InvalidChannel)
            );
            assert_eq!(
                xadc.channel_setup(&config(0, Gain::TWO, Reference::Internal)),
                Err(AdcError::NotSupported)
            );
            assert_eq!(
                xadc.channel_setup(&config(0, Gain::ONE, Reference::Vdd)),
                Err(AdcError::NotSupported)
            );
            let mut out = [0; 1];
            let mut sequence = Sequence {
                channels: 1 << 1,
                resolution: 12,
                oversampling: 0,
                buffer: &mut out,
            };
            assert_eq!(xadc.read(&mut sequence), Err(AdcError::InvalidChannel));
            let mut sequence = Sequence {
                channels: 1,
                resolution: 13,
                oversampling: 0,
                buffer: &mut out,
            };
            assert_eq!(xadc.read(&mut sequence), Err(AdcError::NotSupported));
            let mut sequence = Sequence {
                channels: 1,
                resolution: 12,
                oversampling: 1,
                buffer: &mut out,
            };
            assert_eq!(xadc.read(&mut sequence), Err(AdcError::NotSupported));
            let mut sequence = Sequence {
                channels: 1 | 1 << 3,
                resolution: 12,
                oversampling: 0,
                buffer: &mut out,
            };
            assert_eq!(xadc.read(&mut sequence), Err(AdcError::BufferTooSmall));
            let mut sequence = Sequence {
                channels: 0,
                resolution: 12,
                oversampling: 0,
                buffer: &mut out,
            };
            assert_eq!(xadc.read(&mut sequence), Err(AdcError::InvalidChannel));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup(emul: &mut Emul<4>, channel: u8) {
        let config = ChannelConfig {
            channel,
            gain: Gain::ONE,
            reference: Reference::Internal,
        };
        emul.channel_setup(&config).unwrap();
    }

    #[test]
    fn a_voltage_comes_to_the_right_code_and_back() {
        let mut emul = Emul::<4>::new(3300, 5000, 12);
        setup(&mut emul, 0);
        emul.set_input(0, 1650).unwrap();
        let mut out = [0; 1];
        let mut sequence = Sequence {
            channels: 1,
            resolution: 12,
            oversampling: 0,
            buffer: &mut out,
        };
        emul.read(&mut sequence).unwrap();
        assert_eq!(out[0], 2048);
        assert_eq!(raw_to_millivolts(2048, 3300, Gain::ONE, 12), 1650);
    }

    #[test]
    fn past_the_reference_it_stops_at_full_scale() {
        let mut emul = Emul::<4>::new(3300, 5000, 10);
        setup(&mut emul, 1);
        emul.set_input(1, 5000).unwrap();
        let mut out = [0; 1];
        let mut sequence = Sequence {
            channels: 2,
            resolution: 10,
            oversampling: 0,
            buffer: &mut out,
        };
        emul.read(&mut sequence).unwrap();
        assert_eq!(out[0], 1023);
    }

    #[test]
    fn gain_and_reference_change_the_code_and_the_arithmetic_undoes_it() {
        let mut emul = Emul::<4>::new(1000, 2000, 12);
        emul.channel_setup(&ChannelConfig {
            channel: 0,
            gain: Gain::TWO,
            reference: Reference::Vdd,
        })
        .unwrap();
        emul.channel_setup(&ChannelConfig {
            channel: 1,
            gain: Gain::ONE_HALF,
            reference: Reference::Internal,
        })
        .unwrap();
        emul.set_input(0, 500).unwrap();
        emul.set_input(1, 500).unwrap();
        let mut out = [0; 2];
        let mut sequence = Sequence {
            channels: 3,
            resolution: 12,
            oversampling: 0,
            buffer: &mut out,
        };
        emul.read(&mut sequence).unwrap();
        assert_eq!(out, [2048, 1024]);
        assert_eq!(raw_to_millivolts(u32::from(out[0]), 2000, Gain::TWO, 12), 500);
        assert_eq!(raw_to_millivolts(u32::from(out[1]), 1000, Gain::ONE_HALF, 12), 500);
    }

    #[test]
    fn oversampling_averages_what_it_took() {
        let mut emul = Emul::<4>::new(4096, 4096, 12);
        setup(&mut emul, 0);
        emul.set_input(0, 1000).unwrap();
        emul.set_noise(2);
        let mut out = [0; 1];
        let mut sequence = Sequence {
            channels: 1,
            resolution: 12,
            oversampling: 2,
            buffer: &mut out,
        };
        emul.read(&mut sequence).unwrap();
        // Of 1000, 1002, 1004 and 1006.
        assert_eq!(out[0], 1003);
    }

    #[test]
    fn it_refuses_what_it_cannot_do() {
        let mut emul = Emul::<4>::new(3300, 5000, 12);
        setup(&mut emul, 0);
        let mut out = [0; 1];
        let mut sequence = Sequence {
            channels: 2,
            resolution: 12,
            oversampling: 0,
            buffer: &mut out,
        };
        assert_eq!(emul.read(&mut sequence), Err(AdcError::InvalidChannel));
        let mut sequence = Sequence {
            channels: 1,
            resolution: 13,
            oversampling: 0,
            buffer: &mut out,
        };
        assert_eq!(emul.read(&mut sequence), Err(AdcError::NotSupported));
        let mut sequence = Sequence {
            channels: 1 << 5,
            resolution: 12,
            oversampling: 0,
            buffer: &mut out,
        };
        assert_eq!(emul.read(&mut sequence), Err(AdcError::InvalidChannel));
        let mut empty = [0; 0];
        let mut sequence = Sequence {
            channels: 1,
            resolution: 12,
            oversampling: 0,
            buffer: &mut empty,
        };
        assert_eq!(emul.read(&mut sequence), Err(AdcError::BufferTooSmall));
        assert_eq!(
            emul.channel_setup(&ChannelConfig {
                channel: 9,
                gain: Gain::ONE,
                reference: Reference::Vdd
            }),
            Err(AdcError::InvalidChannel)
        );
        assert_eq!(emul.set_input(9, 0), Err(AdcError::InvalidChannel));
    }
}
