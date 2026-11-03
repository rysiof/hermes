//! Virtio, with no hardware in sight: split virtqueues, feature negotiation, the MMIO and PCI
//! register layouts, and the protocols of the random number, block and network devices.
//!
//! All of it sits on two small traits. `Registers` is a window of a device's registers, and
//! `SharedMemory` is the block of memory the rings and buffers live in. A driver supplies those
//! and nothing else, so everything here runs on the host against a model of a device, which can
//! lie. Nothing a device says is believed without a check: not an index, not a length.
//!
//! Requests and data all go through `SharedMemory`, rather than pointing a device at whatever
//! buffer the caller has. That costs a copy. In return a device that never answers can't scribble
//! later on a stack frame that has gone, and the caller's buffer needn't be reachable by a device.

pub mod blk;
pub mod crypto;
pub mod gpu;
pub mod input;
pub mod net;
pub mod queue;
pub mod rng;
pub mod snd;
pub mod transport;

#[cfg(test)]
mod model;

/// Device type numbers, which both transports report.
pub const DEVICE_NET: u32 = 1;
pub const DEVICE_BLK: u32 = 2;
pub const DEVICE_RNG: u32 = 4;
pub const DEVICE_GPU: u32 = 16;
pub const DEVICE_INPUT: u32 = 18;
pub const DEVICE_CRYPTO: u32 = 20;
pub const DEVICE_SOUND: u32 = 25;

/// The device follows the virtio 1.0 specification, rather than the legacy interface.
pub const F_VERSION_1: u64 = 1 << 32;

const STATUS_ACKNOWLEDGE: u8 = 1;
const STATUS_DRIVER: u8 = 2;
const STATUS_DRIVER_OK: u8 = 4;
const STATUS_FEATURES_OK: u8 = 8;
const STATUS_FAILED: u8 = 128;

/// How many times configuration is read waiting for it to hold still.
const CONFIG_TRIES: usize = 16;

/// Why a virtio operation failed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum VirtioError {
    /// No device of this type is on any transport.
    NotFound,
    /// The device only speaks the legacy interface, or lacks something this code needs.
    Unsupported,
    /// The device refused the features it was offered back.
    FeaturesRefused,
    /// The device took too long.
    Timeout,
    /// The device said something impossible. It has been reset, and stays out of use.
    Corrupt,
    /// This failed earlier, and the device has been stopped.
    Broken,
    /// No room in the queue for now.
    Full,
    /// A buffer that doesn't fit in the memory given, or that nobody could use.
    BadBuffer,
    /// The device reported that the request failed.
    Device,
}

impl VirtioError {
    /// As an errno, for a device's `init` to return.
    pub const fn code(self) -> i32 {
        match self {
            Self::NotFound => -19,
            Self::Unsupported | Self::FeaturesRefused => -95,
            Self::Timeout => -110,
            Self::Corrupt | Self::Broken | Self::Device => -5,
            Self::Full => -11,
            Self::BadBuffer => -22,
        }
    }
}

/// The memory rings and buffers live in, which a device reads and writes behind the compiler's
/// back. Physically contiguous, aligned to at least 16 bytes, and little-endian to the device.
pub trait SharedMemory {
    /// The address a device uses for the start of this memory.
    fn base(&self) -> u64;
    fn size(&self) -> usize;
    fn load16(&self, offset: usize) -> u16;
    fn load32(&self, offset: usize) -> u32;
    fn store16(&mut self, offset: usize, value: u16);
    fn store32(&mut self, offset: usize, value: u32);
    fn read(&self, offset: usize, out: &mut [u8]);
    fn write(&mut self, offset: usize, data: &[u8]);
    /// Everything before this is seen by a device before anything after it, whether in this
    /// memory or in the device's registers, and the same the other way round.
    fn barrier(&self);
}

/// What the two ways of reaching a device have in common.
pub trait Transport {
    /// How many times to look for a device to have finished before giving up. It's a count rather
    /// than a time, as nothing at this level has a clock.
    const POLLS: u32;
    /// The device's type, which is 0 if there isn't one.
    fn device_id(&self) -> u32;
    fn status(&self) -> u8;
    fn set_status(&mut self, status: u8);
    fn device_features(&mut self) -> u64;
    fn set_driver_features(&mut self, features: u64);
    /// The largest size a queue can have, which is 0 if the device has no such queue.
    fn queue_max(&mut self, queue: u16) -> u16;
    /// Tells the device where a queue is, and that it can use it.
    fn enable_queue(&mut self, queue: u16, size: u16, rings: queue::RingAddresses) -> Result<(), VirtioError>;
    /// Says that a queue has something new.
    fn notify(&mut self, queue: u16);
    /// Takes what an interrupt was for, and acknowledges it: bit 0 for a queue used, bit 1 for a change of
    /// configuration, and 0 if it wasn't this device's. Only a driver that waits for interrupts asks. One
    /// with no way to tell says 0, so a shared line it's on is never claimed for it.
    fn take_interrupt(&mut self) -> u32 {
        0
    }
    fn config_generation(&self) -> u32;
    fn config8(&self, offset: usize) -> u8;
    fn config16(&self, offset: usize) -> u16;
    fn config32(&self, offset: usize) -> u32;
    fn set_config8(&mut self, offset: usize, value: u8);
}

/// Which of the features a driver wants the device also offers. Virtio 1.0 is not optional here.
pub fn negotiate(offered: u64, wanted: u64) -> Result<u64, VirtioError> {
    if offered & F_VERSION_1 == 0 {
        return Err(VirtioError::Unsupported);
    }
    Ok(offered & (wanted | F_VERSION_1))
}

/// Resets a device, which also stops it using anything it was told about.
pub fn reset<T: Transport>(transport: &mut T) -> Result<(), VirtioError> {
    transport.set_status(0);
    for _ in 0..T::POLLS {
        if transport.status() == 0 {
            return Ok(());
        }
        core::hint::spin_loop();
    }
    Err(VirtioError::Timeout)
}

/// Resets a device and agrees on features, as far as setting up queues. Returns those agreed.
pub fn begin<T: Transport>(transport: &mut T, wanted: u64) -> Result<u64, VirtioError> {
    reset(transport)?;
    transport.set_status(STATUS_ACKNOWLEDGE);
    transport.set_status(STATUS_ACKNOWLEDGE | STATUS_DRIVER);
    let result = agree_features(transport, wanted);
    if result.is_err() {
        transport.set_status(STATUS_ACKNOWLEDGE | STATUS_DRIVER | STATUS_FAILED);
    }
    result
}

fn agree_features<T: Transport>(transport: &mut T, wanted: u64) -> Result<u64, VirtioError> {
    let agreed = negotiate(transport.device_features(), wanted)?;
    transport.set_driver_features(agreed);
    let status = STATUS_ACKNOWLEDGE | STATUS_DRIVER | STATUS_FEATURES_OK;
    transport.set_status(status);
    // The device has the last word, and says it by whether the bit stayed set.
    if transport.status() & STATUS_FEATURES_OK == 0 {
        return Err(VirtioError::FeaturesRefused);
    }
    Ok(agreed)
}

/// Sets up one queue in `memory`, starting at `offset`.
pub fn add_queue<T: Transport, M: SharedMemory, const N: usize>(
    transport: &mut T,
    memory: &mut M,
    index: u16,
    offset: usize,
) -> Result<queue::SplitQueue<N>, VirtioError> {
    let mut queue = queue::SplitQueue::new(transport.queue_max(index), offset)?;
    queue.init(memory)?;
    transport.enable_queue(index, queue.size(), queue.addresses(memory))?;
    Ok(queue)
}

/// Queues are ready, and the device can start.
pub fn finish<T: Transport>(transport: &mut T) {
    transport.set_status(STATUS_ACKNOWLEDGE | STATUS_DRIVER | STATUS_FEATURES_OK | STATUS_DRIVER_OK);
}

/// Reads configuration until the device says it didn't change part way through.
pub fn read_config<T: Transport, R>(transport: &T, read: impl Fn(&T) -> R) -> Result<R, VirtioError> {
    for _ in 0..CONFIG_TRIES {
        let before = transport.config_generation();
        let value = read(transport);
        if transport.config_generation() == before {
            return Ok(value);
        }
    }
    Err(VirtioError::Corrupt)
}

/// Waits for a queue's next finished request, however long the device takes up to its limit.
pub(crate) fn wait_used<T: Transport, M: SharedMemory, const N: usize>(
    queue: &mut queue::SplitQueue<N>,
    memory: &M,
) -> Result<queue::Used, VirtioError> {
    for _ in 0..T::POLLS {
        if let Some(used) = queue.poll_used(memory)? {
            return Ok(used);
        }
        memory.barrier();
        core::hint::spin_loop();
    }
    Err(VirtioError::Timeout)
}
