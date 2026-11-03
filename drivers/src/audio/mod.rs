//! Sound devices. What a stream is, and its states, are in `hermes_kcore::audio`; the waiting is the kernel's,
//! in `hermes::audio`.

pub use hermes_kcore::audio::codec::{Channel, CodecError, Property};
pub use hermes_kcore::audio::{AudioError, Config, Direction, Events, Format, I2s, State, Stats, Trigger};

/// How to find a sound device, by its class alone.
pub type AudioRef = &'static dyn I2s;

#[cfg(CONFIG_I2S_EMUL)]
pub mod emul {
    //! The emulated device, which the kernel drives by a timer, a block at a time.

    use super::*;
    use crate::bus::IrqCell;
    use hermes_kcore::audio::emul::Emul;

    pub struct Device<const SLOTS: usize, const BLOCK: usize> {
        inner: IrqCell<Emul<SLOTS, BLOCK>>,
    }

    impl<const SLOTS: usize, const BLOCK: usize> Device<SLOTS, BLOCK> {
        pub const fn new() -> Self {
            Self {
                inner: IrqCell::new(Emul::new()),
            }
        }

        /// What it's played, as a count of bytes and their FNV-1a.
        pub fn played(&self) -> (u64, u32) {
            self.inner.with(|emul| emul.played())
        }
    }

    impl<const SLOTS: usize, const BLOCK: usize> Default for Device<SLOTS, BLOCK> {
        fn default() -> Self {
            Self::new()
        }
    }

    impl<const SLOTS: usize, const BLOCK: usize> I2s for Device<SLOTS, BLOCK> {
        fn configure(&self, direction: Direction, config: &Config) -> Result<(), AudioError> {
            self.inner.with(|emul| emul.configure(direction, config))
        }

        fn config(&self, direction: Direction) -> Option<Config> {
            self.inner.with(|emul| emul.config(direction))
        }

        fn state(&self, direction: Direction) -> State {
            self.inner.with(|emul| emul.state(direction))
        }

        fn write(&self, block: &[u8], now: u64) -> Result<(), AudioError> {
            self.inner.with(|emul| emul.write(block, now))
        }

        fn read(&self, out: &mut [u8], now: u64) -> Result<usize, AudioError> {
            self.inner.with(|emul| emul.read(out, now))
        }

        fn trigger(&self, direction: Direction, trigger: Trigger, now: u64) -> Result<(), AudioError> {
            self.inner.with(|emul| emul.trigger(direction, trigger, now))
        }

        fn service(&self, now: u64) -> Events {
            self.inner.with(|emul| emul.tick(now))
        }

        fn stats(&self, direction: Direction) -> Stats {
            self.inner.with(|emul| emul.stats(direction))
        }

        fn slots(&self) -> usize {
            SLOTS
        }

        fn interrupt(&self) -> Option<(u32, u8)> {
            None
        }

        fn set_property(&self, property: Property, channel: Channel) -> Result<(), CodecError> {
            self.inner.with(|emul| emul.set_property(property, channel))
        }

        fn apply_properties(&self) {
            self.inner.with(|emul| emul.apply_properties());
        }
    }

    macro_rules! define_emul {
        ($node:ident) => {
            pub mod $node {
                use super::*;
                use hermes_dt::nodes::$node as node;

                pub static I2S: Device<{ node::BLOCKS as usize }, { node::BLOCK_SIZE as usize }> = Device::new();
                static API: AudioRef = &I2S;

                hermes_kcore::device_define!(pub DEVICE, node = hermes_dt::nodes::$node, level = PreKernel1, api = &API);
            }
        };
    }

    hermes_dt::dt_foreach_okay_hermes_i2s_emul!(define_emul);
}

#[cfg(CONFIG_I2S_VIRTIO)]
pub mod virtio {
    //! Virtio's sound device, on either transport, by interrupt. Everything's behind interrupts masked, the
    //! commands too, which are answered in microseconds, so that the interrupt never finds it half done.

    use super::*;
    use crate::bus::IrqCell;
    use crate::virtio::{DmaBlock, Interrupt, Memory, Transport, find_with_interrupt};
    use core::sync::atomic::{AtomicU32, Ordering};
    use hermes_kcore::virtio::snd::{Description, MEMORY, SLOTS, StreamInfo, VirtioSound};
    use hermes_kcore::virtio::{DEVICE_SOUND, VirtioError};

    type Inner = VirtioSound<Transport, Memory>;

    /// No line, for a device found where the devicetree doesn't say where its interrupt is.
    const NO_LINE: u32 = u32::MAX;

    pub struct Sound {
        device: IrqCell<Option<Inner>>,
        line: AtomicU32,
        priority: AtomicU32,
    }

    impl Sound {
        pub const fn new() -> Self {
            Self {
                device: IrqCell::new(None),
                line: AtomicU32::new(NO_LINE),
                priority: AtomicU32::new(0),
            }
        }

        fn start(&self, block: &'static DmaBlock<MEMORY>) -> Result<(), VirtioError> {
            let (transport, interrupt): (Transport, Option<Interrupt>) = find_with_interrupt(DEVICE_SOUND)?;
            let sound = VirtioSound::new(transport, block.memory())?;
            self.device.with(|device| *device = Some(sound));
            if let Some((line, priority)) = interrupt {
                self.priority.store(u32::from(priority), Ordering::Relaxed);
                self.line.store(line, Ordering::Release);
            }
            Ok(())
        }

        fn with<R>(&self, f: impl FnOnce(&mut Inner) -> Result<R, AudioError>) -> Result<R, AudioError> {
            self.device
                .with(|device| device.as_mut().map_or(Err(AudioError::Device), f))
        }

        /// What the device says about itself, and the streams it's using each way.
        pub fn description(&self) -> Option<(Description, StreamInfo, StreamInfo)> {
            self.device.with(|device| {
                device.as_ref().map(|d| {
                    let (output, input) = d.streams();
                    (d.description(), output, input)
                })
            })
        }
    }

    impl Default for Sound {
        fn default() -> Self {
            Self::new()
        }
    }

    impl I2s for Sound {
        fn configure(&self, direction: Direction, config: &Config) -> Result<(), AudioError> {
            self.with(|d| d.configure(direction, config))
        }

        fn config(&self, direction: Direction) -> Option<Config> {
            self.device
                .with(|device| device.as_ref().and_then(|d| d.config(direction)))
        }

        fn state(&self, direction: Direction) -> State {
            self.device
                .with(|device| device.as_ref().map_or(State::NotReady, |d| d.state(direction)))
        }

        fn write(&self, block: &[u8], now: u64) -> Result<(), AudioError> {
            self.with(|d| d.write(block, now))
        }

        fn read(&self, out: &mut [u8], now: u64) -> Result<usize, AudioError> {
            self.with(|d| d.read(out, now))
        }

        fn trigger(&self, direction: Direction, trigger: Trigger, now: u64) -> Result<(), AudioError> {
            self.with(|d| d.trigger(direction, trigger, now))
        }

        fn service(&self, now: u64) -> Events {
            self.device
                .with(|device| device.as_mut().map(|d| d.service(now)).unwrap_or_default())
        }

        fn stats(&self, direction: Direction) -> Stats {
            self.device
                .with(|device| device.as_ref().map(|d| d.stats(direction)).unwrap_or_default())
        }

        fn slots(&self) -> usize {
            SLOTS
        }

        fn interrupt(&self) -> Option<(u32, u8)> {
            let line = self.line.load(Ordering::Acquire);
            (line != NO_LINE).then(|| (line, self.priority.load(Ordering::Relaxed) as u8))
        }

        fn set_property(&self, property: Property, channel: Channel) -> Result<(), CodecError> {
            self.device
                .with(|device| device.as_mut().map_or(Ok(()), |d| d.set_property(property, channel)))
        }

        fn apply_properties(&self) {
            self.device.with(|device| {
                if let Some(d) = device {
                    d.apply_properties();
                }
            });
        }
    }

    macro_rules! define_virtio_sound {
        ($node:ident) => {
            pub mod $node {
                use super::*;
                use hermes_kcore::device::Device;

                static BLOCK: DmaBlock<MEMORY> = DmaBlock::new();
                pub static SOUND: Sound = Sound::new();
                static API: AudioRef = &SOUND;

                fn init(_device: &'static Device) -> Result<(), i32> {
                    SOUND.start(&BLOCK).map_err(VirtioError::code)
                }

                hermes_kcore::device_define!(
                    pub DEVICE,
                    node = hermes_dt::nodes::$node,
                    level = PreKernel1,
                    init = init,
                    api = &API,
                );
            }
        };
    }

    hermes_dt::dt_foreach_okay_virtio_device25!(define_virtio_sound);
}
