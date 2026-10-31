//! DMA controllers. What a transfer is and how one goes along are in `hermes_kcore::dma`: what's here opens
//! registers, and gives a device the addresses it's asked to. A controller's `api` in the device
//! model is a `DmaRef`. `hermes::dma` has what a caller wants, which is a safe way to use one.

#[cfg(CONFIG_DMA_EDU)]
pub mod edu;
#[cfg(CONFIG_DMA_EMUL)]
pub mod emul;
#[cfg(CONFIG_DMA_PDMA)]
pub mod pdma;
#[cfg(CONFIG_DMA_PL08X)]
pub mod pl08x;
#[cfg(CONFIG_DMA_PL330)]
pub mod pl330;
#[cfg(CONFIG_DMA_ZDMA)]
pub mod zdma;

use crate::bus::IrqCell;
use hermes_kcore::dma::{
    Action, Block, Capabilities, ChannelCore, ChannelSet, Config, DeviceAddress, DmaError, Event, Setup, Status,
};

const BLOCKS: usize = hermes_config::DMA_MAX_BLOCKS as usize;

unsafe extern "Rust" {
    /// Puts what's been written to memory that a device reads, where it can see it.
    safe fn hermes_dma_clean(address: usize, size: usize);
}

/// The one place where the address a CPU uses for something becomes the one a bus master does. All memory's
/// mapped to itself today, on every board. With paging that's not so, and this is what has to change.
pub fn device_address(address: usize) -> DeviceAddress {
    address as DeviceAddress
}

#[cfg_attr(not(any(CONFIG_DMA_PL08X, CONFIG_DMA_PL330, CONFIG_DMA_ZDMA)), allow(dead_code))]
/// Lets a device see what the driver's written for it, such as chain descriptors or a program. Only
/// read by a device, so nothing that might be in a cache's a problem: this is `ToDevice`.
pub fn clean_for_device<T>(what: *const T, count: usize) {
    hermes_dma_clean(what as usize, count * size_of::<T>());
}

/// What a controller does, whichever. Zephyr's `dma_request_channel` is [`DmaController::request_channel`],
/// `dma_config` is [`DmaController::configure`], and so on. They're not free functions here, as they
/// are there, since it's a trait object in the device model that's being asked.
pub trait DmaController {
    fn capabilities(&self) -> Capabilities;

    /// The lowest free channel that `filter` accepts, if it's given.
    fn request_channel(&self, filter: Option<fn(u32) -> bool>) -> Result<u32, DmaError>;

    /// Gives one back, stopping it if it needs that. `Busy` means the device is still finishing, and
    /// it's still the caller's: ask again later. Nothing else may be using a channel given back.
    fn release_channel(&self, channel: u32) -> Result<(), DmaError>;

    /// Gets a channel ready to do this. It can't be running. The chain's copied.
    ///
    /// # Safety
    /// When started, the device reads and writes the memory the blocks name, until [`Status::busy`]
    /// says it's finished. That memory has to be there to use for that whole time, not touched by
    /// anything else that minds, and ready for a device, as `hermes::cache::dma_sync_for_device` says.
    /// The same goes for each time it's started again. Addresses are from [`device_address`].
    unsafe fn configure(&self, channel: u32, config: &Config) -> Result<(), DmaError>;

    /// Starts what's configured, from the first block.
    fn start(&self, channel: u32) -> Result<(), DmaError>;

    /// Stops it. It's fine if it's not running. Once [`Status::busy`] is false the device won't touch
    /// memory again, and that might take a while: a device that can't be stopped does what it was
    /// told first. By then, no callback's going to come, either, for what's stopped.
    fn stop(&self, channel: u32) -> Result<(), DmaError>;

    /// Stops it making progress, at the next block unless the hardware has a way to pause a chain,
    /// and it's `Unsupported` if it's running a chain that it can't. The memory stays the device's.
    fn suspend(&self, channel: u32) -> Result<(), DmaError>;

    fn resume(&self, channel: u32) -> Result<(), DmaError>;

    /// A new source, destination and size, as one block, on what's configured: `dma_reload`.
    ///
    /// # Safety
    /// As for [`DmaController::configure`].
    unsafe fn reload(
        &self,
        channel: u32,
        source: DeviceAddress,
        dest: DeviceAddress,
        size: usize,
    ) -> Result<(), DmaError>;

    fn status(&self, channel: u32) -> Result<Status, DmaError>;
}

/// How to find a controller, by its class alone.
pub type DmaRef = &'static (dyn DmaController + Sync);

/// A controller's registers. All of these run with interrupts masked, so they have to be quick.
pub trait Hardware: Sync {
    fn capabilities(&self) -> Capabilities;

    /// Starts one block, with an interrupt or the like at its end.
    fn start_block(&self, channel: u32, setup: &Setup, block: &Block) -> Result<(), DmaError>;

    /// Starts a chain, with an interrupt at its end. It's only asked if it says it can do this.
    fn start_chain(&self, _channel: u32, _setup: &Setup, _blocks: &[Block]) -> Result<(), DmaError> {
        Err(DmaError::Unsupported)
    }

    /// Stops what's running, if it can, as soon as it can, and if it can't, that's that.
    fn stop(&self, channel: u32);

    /// Whether it may still touch memory, or be about to tell anyone about something.
    fn is_busy(&self, channel: u32) -> bool;

    /// Whether it can be given something new. A callback gets to start a channel again, from
    /// inside something that [`Hardware::is_busy`] counts as busy.
    fn can_start(&self, channel: u32) -> bool {
        !self.is_busy(channel)
    }

    /// How much is left of the block or chain that's running, if it can say.
    fn remaining(&self, _channel: u32) -> Option<u64> {
        None
    }

    /// Holds a chain that's running, and lets it go. Between blocks needs nothing from here.
    fn suspend_chain(&self, _channel: u32) -> Result<(), DmaError> {
        Err(DmaError::Unsupported)
    }

    fn resume_chain(&self, _channel: u32) -> Result<(), DmaError> {
        Err(DmaError::Unsupported)
    }

    /// A channel's been handed out or given back, for hardware that has a claim of its own.
    fn channel_requested(&self, _channel: u32) {}
    fn channel_released(&self, _channel: u32) {}

    /// Something's changed, after interrupts are back on, for what's got a thread to wake.
    fn kick(&self) {}
}

struct Channels<const CHANNELS: usize> {
    set: ChannelSet,
    cores: [ChannelCore<BLOCKS>; CHANNELS],
}

/// What's the same about every controller: who has which channel, and what comes next on each. Being told
/// about a channel that doesn't exist or hasn't been requested is an error.
pub struct Controller<H, const CHANNELS: usize> {
    hardware: H,
    channels: IrqCell<Channels<CHANNELS>>,
    /// Run just before the hardware's told to start, for a test to get at it.
    start_hook: IrqCell<Option<fn(u32)>>,
}

impl<H: Hardware, const CHANNELS: usize> Controller<H, CHANNELS> {
    pub const fn new(hardware: H) -> Self {
        Self {
            hardware,
            channels: IrqCell::new(Channels {
                set: ChannelSet::new(CHANNELS as u32),
                cores: [ChannelCore::new(); CHANNELS],
            }),
            start_hook: IrqCell::new(None),
        }
    }

    pub fn hardware(&self) -> &H {
        &self.hardware
    }

    /// Something to run in place of nothing, just before the hardware's told to go, so that a test can
    /// get the hardware into a state nothing else would: that's the only way to some of its errors.
    pub fn set_start_hook(&self, hook: Option<fn(u32)>) {
        self.start_hook.with(|slot| *slot = hook);
    }

    fn with_channel<R>(
        &self,
        channel: u32,
        f: impl FnOnce(&mut ChannelCore<BLOCKS>, &H) -> Result<R, DmaError>,
    ) -> Result<R, DmaError> {
        if channel as usize >= CHANNELS {
            return Err(DmaError::BadChannel);
        }
        self.channels.with(|channels| {
            if !channels.set.is_taken(channel) {
                return Err(DmaError::NotRequested);
            }
            f(&mut channels.cores[channel as usize], &self.hardware)
        })
    }

    fn run(&self, channel: u32, core: &mut ChannelCore<BLOCKS>, action: Action) -> Result<(), DmaError> {
        let hook = self.start_hook.with(|slot| *slot);
        if matches!(action, Action::Block(_) | Action::Chain)
            && let Some(hook) = hook
        {
            hook(channel);
        }
        let result = match action {
            Action::None => Ok(()),
            Action::Block(block) => self.hardware.start_block(channel, core.setup(), &block),
            Action::Chain => self.hardware.start_chain(channel, core.setup(), core.blocks()),
        };
        if let Err(error) = result {
            core.start_failed(error);
        }
        result
    }

    /// The hardware's finished what it was last given. For its interrupt to call, or its worker.
    pub fn on_done(&self, channel: u32) {
        let told = self.channels.with(|channels| {
            let core = channels.cores.get_mut(channel as usize)?;
            let event = core.on_done()?;
            Some((core.callback(), event))
        });
        if let Some((Some((callback, arg)), event)) = told {
            callback(arg, channel, event);
        }
        self.continue_after_callback(channel);
    }

    fn continue_after_callback(&self, channel: u32) {
        let failed = self.channels.with(|channels| {
            let core = channels.cores.get_mut(channel as usize)?;
            let action = core.take_next();
            if action == Action::None {
                return None;
            }
            let callback = core.callback();
            self.run(channel, core, action).err().map(|error| (callback, error))
        });
        self.hardware.kick();
        if let Some((Some((callback, arg)), error)) = failed {
            callback(arg, channel, Event::Error(error));
        }
    }

    /// The hardware says it's gone wrong. For its interrupt to call.
    pub fn on_error(&self, channel: u32, error: DmaError) {
        let told = self.channels.with(|channels| {
            let core = channels.cores.get_mut(channel as usize)?;
            let event = core.on_error(error)?;
            self.hardware.stop(channel);
            Some((core.callback(), event))
        });
        if let Some((Some((callback, arg)), event)) = told {
            callback(arg, channel, event);
        }
    }
}

impl<H: Hardware, const CHANNELS: usize> DmaController for Controller<H, CHANNELS> {
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            max_blocks: self.hardware.capabilities().max_blocks.min(BLOCKS),
            ..self.hardware.capabilities()
        }
    }

    fn request_channel(&self, filter: Option<fn(u32) -> bool>) -> Result<u32, DmaError> {
        self.channels.with(|channels| {
            let channel = channels.set.request(filter)?;
            channels.cores[channel as usize].clear();
            self.hardware.channel_requested(channel);
            Ok(channel)
        })
    }

    fn release_channel(&self, channel: u32) -> Result<(), DmaError> {
        if channel as usize >= CHANNELS {
            return Err(DmaError::BadChannel);
        }
        let result = self.channels.with(|channels| {
            if !channels.set.is_taken(channel) {
                return Err(DmaError::NotRequested);
            }
            if channels.cores[channel as usize].stop() {
                self.hardware.stop(channel);
            }
            if self.hardware.is_busy(channel) {
                return Err(DmaError::Busy);
            }
            self.hardware.channel_released(channel);
            channels.cores[channel as usize].clear();
            channels.set.release(channel)
        });
        self.hardware.kick();
        result
    }

    unsafe fn configure(&self, channel: u32, config: &Config) -> Result<(), DmaError> {
        let capabilities = self.capabilities();
        self.with_channel(channel, |core, hardware| {
            // It was stopped, which isn't to say it's finished yet.
            if !hardware.can_start(channel) {
                return Err(DmaError::Busy);
            }
            core.configure(config, &capabilities)
        })
    }

    fn start(&self, channel: u32) -> Result<(), DmaError> {
        self.with_channel(channel, |core, hardware| {
            if !hardware.can_start(channel) {
                return Err(DmaError::Busy);
            }
            let action = core.start()?;
            self.run(channel, core, action)
        })?;
        self.hardware.kick();
        Ok(())
    }

    fn stop(&self, channel: u32) -> Result<(), DmaError> {
        self.with_channel(channel, |core, hardware| {
            if core.stop() {
                hardware.stop(channel);
            }
            Ok(())
        })?;
        self.hardware.kick();
        Ok(())
    }

    fn suspend(&self, channel: u32) -> Result<(), DmaError> {
        self.with_channel(channel, |core, hardware| {
            if core.suspend()?
                && let Err(error) = hardware.suspend_chain(channel)
            {
                // It's still running, whatever it was asked: the chain's its own.
                let _ = core.resume();
                return Err(error);
            }
            Ok(())
        })
    }

    fn resume(&self, channel: u32) -> Result<(), DmaError> {
        self.with_channel(channel, |core, hardware| match core.resume()? {
            Action::Chain => hardware.resume_chain(channel),
            action => self.run(channel, core, action),
        })?;
        self.hardware.kick();
        Ok(())
    }

    unsafe fn reload(
        &self,
        channel: u32,
        source: DeviceAddress,
        dest: DeviceAddress,
        size: usize,
    ) -> Result<(), DmaError> {
        let capabilities = self.capabilities();
        self.with_channel(channel, |core, hardware| {
            if !hardware.can_start(channel) {
                return Err(DmaError::Busy);
            }
            core.reload(source, dest, size, &capabilities)
        })
    }

    fn status(&self, channel: u32) -> Result<Status, DmaError> {
        self.with_channel(channel, |core, hardware| {
            Ok(core.status(hardware.is_busy(channel), hardware.remaining(channel)))
        })
    }
}

/// A word in a device's register block.
#[cfg_attr(
    not(any(CONFIG_DMA_PL08X, CONFIG_DMA_PL330, CONFIG_DMA_ZDMA, CONFIG_DMA_PDMA)),
    allow(dead_code)
)]
pub(crate) fn read32(address: usize) -> u32 {
    // SAFETY: drivers only name their own devices' registers, from the devicetree.
    unsafe { (address as *const u32).read_volatile() }
}

#[cfg_attr(
    not(any(CONFIG_DMA_PL08X, CONFIG_DMA_PL330, CONFIG_DMA_ZDMA, CONFIG_DMA_PDMA)),
    allow(dead_code)
)]
pub(crate) fn write32(address: usize, value: u32) {
    // SAFETY: as in `read32`.
    unsafe { (address as *mut u32).write_volatile(value) }
}

/// What the driver writes for a channel's hardware to read, in memory of its own, where nothing else
/// can share a cache line with it. The controller keeps each channel to one thing at a time.
#[cfg_attr(not(any(CONFIG_DMA_PL08X, CONFIG_DMA_PL330, CONFIG_DMA_ZDMA)), allow(dead_code))]
#[repr(C, align(128))]
pub(crate) struct DeviceMemory<T, const CHANNELS: usize>(core::cell::UnsafeCell<[T; CHANNELS]>);

// SAFETY: a channel's is only reached by what's been told to start that channel, one at a time, with
// interrupts masked.
unsafe impl<T: Send, const CHANNELS: usize> Sync for DeviceMemory<T, CHANNELS> {}

#[cfg_attr(not(any(CONFIG_DMA_PL08X, CONFIG_DMA_PL330, CONFIG_DMA_ZDMA)), allow(dead_code))]
impl<T, const CHANNELS: usize> DeviceMemory<T, CHANNELS> {
    pub const fn new(value: [T; CHANNELS]) -> Self {
        Self(core::cell::UnsafeCell::new(value))
    }

    /// One channel's, and while this is out, nothing's running on it.
    #[allow(clippy::mut_from_ref)]
    pub fn channel(&self, channel: u32) -> &mut T {
        // SAFETY: as for `Sync`. The hardware only reads it once told to go, after this has gone.
        unsafe { &mut (*self.0.get())[channel as usize] }
    }
}
