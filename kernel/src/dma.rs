//! DMA, as Zephyr's `drivers/dma.h`, reached through the device model, and in Rust's way where a buffer's
//! concerned: find a controller by its devicetree label, and either use it as Zephyr would, through
//! [`DmaController`], which is `unsafe` where it takes addresses, or give a [`Channel`] buffers to own.
//!
//! ```ignore
//! let channel = hermes::dma::Channel::request(hermes::dma::get("dma0").unwrap())?;
//!
//! // Owned: the CPU has no way to touch `rx` until the device has finished with it.
//! let transfer = channel.transfer(tx, rx, Options::new())?;  // tx: &'static [u8], rx: &'static mut [u8]
//! let Finished { source, dest, channel, result } = transfer.wait();
//!
//! // Borrowed, for buffers on a stack, with what makes that safe being that it can't return early:
//! channel.copy(&tx, &mut rx)?;
//! channel.scope(|scope| {
//!     let transfer = scope.start(&tx, &mut rx)?;
//!     do_something_else();
//!     transfer.wait()
//! })?;
//! ```
//!
//! # What makes this sound
//!
//! A device writes where it's told, whatever Rust knows about, and only stops when asked. So what's handed to
//! a device must stay valid and untouched until it's finished, and nothing that a caller can do, including
//! nothing at all, can be what ends that early. A destructor isn't enough for that: `mem::forget` is safe.
//!
//! - [`Transfer`] owns its buffers, by value, in the types of [`DmaSource`] and [`DmaSink`]. They're `'static`
//!   and don't move when they do, so that if a `Transfer` is forgotten, a device that carries on is writing on
//!   memory nobody else can get at, for ever. That's a leak and not a bug. If it's dropped, it stops the
//!   device, and waits until it has really stopped.
//! - [`Scope`], as `std::thread::scope`, is for what's borrowed. The function that makes it doesn't return until
//!   whatever's in it has stopped, whatever becomes of the handles inside. [`Channel::copy`] waits by itself.
//!
//! Neither has a way round a thread being killed, by [`crate::thread::Thread::kill`], in a [`Scope`] or
//! a [`Channel::copy`]: it's for the killer not to do that. A panic ends the system, so it's not a way out of one.
//!
//! # Caches
//!
//! All of it goes through [`crate::cache`], which does nothing when nothing's needed. A destination has to
//! have its lines to itself, as no sequence can make it right otherwise: [`DmaError::SharedCacheLine`]
//! refuses it, with the buffers given back, before anything's happened. [`crate::cache::DmaAligned`] is
//! how not to be refused. See `docs/DESIGN.md` §7.24.

use crate::cache::{self, DmaDirection};
pub use hermes_drivers::dma::{DmaController, DmaRef, device_address};
use hermes_kcore::dma::blocks_from_segments;
pub use hermes_kcore::dma::{
    Adjust, Block, Callback, Capabilities, Config, DeviceAddress, Direction, DmaError, Event, Invalid, Notify, State,
    Status,
};

const MAX_BLOCKS: usize = hermes_config::DMA_MAX_BLOCKS as usize;

/// The controller with this devicetree label or path, if it's started.
pub fn get(name: &str) -> Option<DmaRef> {
    let device = crate::device::get(name)?;
    device.is_ready().then(|| device.api::<DmaRef>().copied())?
}

/// Lets something happen until the next look. Nobody's told by the interrupt, since nothing knows where
/// the one waiting is, so this is a look per tick. From what can't wait, there's nothing but to spin.
fn pause() {
    if crate::irq::in_isr() {
        core::hint::spin_loop();
    } else {
        crate::time::sleep(1);
    }
}

/// A channel of a controller, until it's dropped. It's the owner of what happens on it.
pub struct Channel {
    controller: DmaRef,
    number: u32,
}

impl Channel {
    /// The lowest free channel.
    pub fn request(controller: DmaRef) -> Result<Self, DmaError> {
        Self::request_filtered(controller, None)
    }

    /// The lowest free channel that `filter` accepts.
    pub fn request_filtered(controller: DmaRef, filter: Option<fn(u32) -> bool>) -> Result<Self, DmaError> {
        let number = controller.request_channel(filter)?;
        Ok(Self { controller, number })
    }

    pub fn number(&self) -> u32 {
        self.number
    }

    pub fn controller(&self) -> DmaRef {
        self.controller
    }

    /// Stops whatever's happening, and doesn't return until the device is done with memory. A device
    /// that can't be stopped makes this as long as what it was told to do.
    fn quiesce(&self) {
        // It's ours, so there's no reason for this to fail.
        let _ = self.controller.stop(self.number);
        self.wait_until_idle();
    }

    fn wait_until_idle(&self) {
        while self.controller.status(self.number).is_ok_and(|status| status.busy) {
            pause();
        }
    }

    fn outcome(&self) -> Result<(), DmaError> {
        match self.controller.status(self.number)?.state {
            State::Done => Ok(()),
            State::Failed(error) => Err(error),
            State::Stopped => Err(DmaError::Stopped),
            _ => Err(DmaError::Device),
        }
    }

    fn is_finished(&self) -> bool {
        self.controller
            .status(self.number)
            .is_ok_and(|status| !status.busy && !matches!(status.state, State::Running | State::Suspended))
    }

    /// Hands a controller what's ready, from a list of pieces at each end.
    fn begin(
        &self,
        direction: Direction,
        sources: &[(DeviceAddress, usize)],
        dests: &[(DeviceAddress, usize)],
        adjust: (Adjust, Adjust),
        options: &Options,
    ) -> Result<(), DmaError> {
        let mut blocks = [Block::new(0, 0, 0); MAX_BLOCKS];
        let count = blocks_from_segments(sources, dests, &mut blocks)?;
        for block in &mut blocks[..count] {
            block.source_adjust = adjust.0;
            block.dest_adjust = adjust.1;
            // As many blocks as the other end needs, all to the same place.
            if adjust.0 == Adjust::Fixed {
                block.source = sources[0].0;
            }
            if adjust.1 == Adjust::Fixed {
                block.dest = dests[0].0;
            }
        }
        let mut config = Config::new(direction, &blocks[..count])
            .data_size(options.data_size)
            .burst(options.burst)
            .notify(options.notify)
            .slot(options.slot);
        config.callback = options.callback;
        // SAFETY: what's asked of this is what each caller here sees to, as they all say.
        unsafe { self.controller.configure(self.number, &config) }?;
        self.controller.start(self.number)
    }

    /// Copies one to the other and returns when it's over, however that went. Both have to be the
    /// same size, and `dest` has to have its cache lines to itself where that counts.
    pub fn copy(&mut self, source: &[u8], dest: &mut [u8]) -> Result<(), DmaError> {
        self.scope(|scope| scope.start(source, dest)?.wait())
    }

    /// For transfers of what's borrowed. Whatever `f` does, or doesn't do, with what's in there, the channel has
    /// stopped by the time this returns, so that it's safe for what's borrowed to be on a stack.
    pub fn scope<'env, F, R>(&'env mut self, f: F) -> R
    where
        F: for<'scope> FnOnce(&'scope Scope<'scope, 'env>) -> R,
    {
        let scope = Scope {
            channel: self,
            finish: FinishCell::new(),
            _scope: core::marker::PhantomData,
            _env: core::marker::PhantomData,
        };
        let result = f(&scope);
        scope.channel.quiesce();
        scope.finish.finish();
        result
    }

    /// Hands the device a source and a destination to own, and starts it. Refused, it gives them back.
    pub fn transfer<S: DmaSource, D: DmaSink>(
        self,
        source: S,
        dest: D,
        options: Options,
    ) -> Result<Transfer<S, D>, Refused<S, D>> {
        self.begin_owned(source, dest, options, Direction::MemoryToMemory)
    }

    /// As [`Channel::transfer`], to a peripheral's register, or wherever `port` says.
    pub fn to_peripheral<S: DmaSource>(
        self,
        source: S,
        port: PeripheralPort,
        options: Options,
    ) -> Result<Transfer<S, PeripheralPort>, Refused<S, PeripheralPort>> {
        self.begin_owned(source, port, options, Direction::MemoryToPeripheral)
    }

    /// As [`Channel::transfer`], from a peripheral's register, or wherever `port` says.
    pub fn from_peripheral<D: DmaSink>(
        self,
        port: PeripheralPort,
        dest: D,
        options: Options,
    ) -> Result<Transfer<PeripheralPort, D>, Refused<PeripheralPort, D>> {
        self.begin_owned(port, dest, options, Direction::PeripheralToMemory)
    }

    fn begin_owned<S: DmaSource, D: DmaSink>(
        self,
        source: S,
        mut dest: D,
        options: Options,
        direction: Direction,
    ) -> Result<Transfer<S, D>, Refused<S, D>> {
        let prepared = (|| {
            let (mut sources, source_count) = segments_of(&source)?;
            let (mut dests, dest_count) = sink_segments_of(&mut dest)?;
            if D::IS_MEMORY {
                check_exclusive(&dests[..dest_count])?;
            }
            for segment in &sources[..source_count] {
                S::sync_for_device(segment.0, segment.1)?;
            }
            for segment in &dests[..dest_count] {
                D::sync_for_device(segment.0, segment.1)?;
            }
            for segment in &mut sources[..source_count] {
                segment.0 = S::device_address(segment.0);
            }
            for segment in &mut dests[..dest_count] {
                segment.0 = D::device_address(segment.0);
            }
            self.begin(
                direction,
                &sources[..source_count],
                &dests[..dest_count],
                (source.adjust(), dest.adjust()),
                &options,
            )
        })();
        match prepared {
            Ok(()) => Ok(Transfer {
                parts: Some(Parts {
                    source,
                    dest,
                    channel: self,
                }),
            }),
            // Nothing's started, so the sync for the CPU that's undoing that has nothing to worry about.
            Err(error) => {
                resync(&mut dest);
                Err(Refused {
                    error,
                    source,
                    dest,
                    channel: self,
                })
            }
        }
    }
}

impl Drop for Channel {
    fn drop(&mut self) {
        while self.controller.release_channel(self.number) == Err(DmaError::Busy) {
            pause();
        }
    }
}

/// Settings of a transfer that has a safe way to go.
#[derive(Clone, Copy)]
pub struct Options {
    pub data_size: u8,
    pub burst: u16,
    pub notify: Notify,
    pub slot: u8,
    pub callback: Option<(Callback, usize)>,
}

impl Options {
    pub const fn new() -> Self {
        Self {
            data_size: 1,
            burst: 1,
            notify: Notify::AtEnd,
            slot: 0,
            callback: None,
        }
    }

    pub const fn data_size(self, data_size: u8) -> Self {
        Self { data_size, ..self }
    }

    pub const fn burst(self, burst: u16) -> Self {
        Self { burst, ..self }
    }

    pub const fn slot(self, slot: u8) -> Self {
        Self { slot, ..self }
    }

    /// What's told how it's going. It runs in an interrupt. Don't look at the buffers from it, as those
    /// are the device's until [`Transfer::wait`] or [`Transfer::cancel`] have finished with them.
    pub const fn callback(self, callback: Callback, arg: usize, notify: Notify) -> Self {
        Self {
            callback: Some((callback, arg)),
            notify,
            ..self
        }
    }
}

impl Default for Options {
    fn default() -> Self {
        Self::new()
    }
}

/// A piece of a list of them, by CPU address until a device is about to be told.
type Segment = (DeviceAddress, usize);
type Segments = [Segment; MAX_BLOCKS];

/// What a device can be given to read, and own while it does.
///
/// # Safety
/// `segment` always gives the same answers, for an object that hasn't been changed, however it's moved: it's memory
/// that it points to, not a part of the value. That memory stays valid for reads, for as long as the object
/// exists, and if the object's forgotten, for ever: so it's `'static`. Having the object means
/// that it's safe for a device to read it, by nothing else writing it.
pub unsafe trait DmaSource: 'static {
    /// How an address goes along.
    #[doc(hidden)]
    fn adjust(&self) -> Adjust {
        Adjust::Increment
    }

    /// The `index`th piece, by address and size. Most things have one.
    fn segment(&self, index: usize) -> Option<(*const u8, usize)>;

    #[doc(hidden)]
    fn sync_for_device(address: DeviceAddress, size: usize) -> Result<(), DmaError> {
        // Nothing can come of this for what a device only reads.
        cache::dma_sync_for_device(address as usize as *const u8, size, DmaDirection::ToDevice)
            .map_err(|_| DmaError::SharedCacheLine)
    }

    #[doc(hidden)]
    fn device_address(address: DeviceAddress) -> DeviceAddress {
        device_address(address as usize)
    }
}

/// What a device can be given to write, and own while it does.
///
/// # Safety
/// As for [`DmaSource`], for writes, and having the object means that nothing else is using that memory at all.
pub unsafe trait DmaSink: 'static {
    #[doc(hidden)]
    fn adjust(&self) -> Adjust {
        Adjust::Increment
    }

    /// Whether it's memory, for all that means for its cache lines.
    #[doc(hidden)]
    const IS_MEMORY: bool = true;

    fn segment_mut(&mut self, index: usize) -> Option<(*mut u8, usize)>;

    #[doc(hidden)]
    fn sync_for_device(address: DeviceAddress, size: usize) -> Result<(), DmaError> {
        cache::dma_sync_for_device(address as usize as *const u8, size, DmaDirection::FromDevice)
            .map_err(|_| DmaError::SharedCacheLine)
    }

    #[doc(hidden)]
    fn device_address(address: DeviceAddress) -> DeviceAddress {
        device_address(address as usize)
    }

    /// The device has finished: forgets what the CPU may have loaded of this meanwhile.
    #[doc(hidden)]
    fn sync_for_cpu(&mut self) {
        let mut index = 0;
        while let Some((address, size)) = self.segment_mut(index) {
            // SAFETY: this object is what says this memory has nobody else, and the device has finished.
            let _ = unsafe { cache::dma_sync_for_cpu(address, size, DmaDirection::FromDevice) };
            index += 1;
        }
    }
}

// SAFETY: these are what's pointed to, and the references can't be anything other than 'static.
unsafe impl DmaSource for &'static [u8] {
    fn segment(&self, index: usize) -> Option<(*const u8, usize)> {
        (index == 0).then_some((self.as_ptr(), self.len()))
    }
}

// SAFETY: as above.
unsafe impl DmaSource for &'static mut [u8] {
    fn segment(&self, index: usize) -> Option<(*const u8, usize)> {
        (index == 0).then_some((self.as_ptr(), self.len()))
    }
}

// SAFETY: as above.
unsafe impl<const N: usize> DmaSource for &'static [u8; N] {
    fn segment(&self, index: usize) -> Option<(*const u8, usize)> {
        (index == 0).then_some((self.as_ptr(), N))
    }
}

// SAFETY: as above.
unsafe impl<const N: usize> DmaSource for &'static mut [u8; N] {
    fn segment(&self, index: usize) -> Option<(*const u8, usize)> {
        (index == 0).then_some((self.as_ptr(), N))
    }
}

// SAFETY: as above.
unsafe impl<const N: usize> DmaSource for &'static cache::DmaAligned<[u8; N]> {
    fn segment(&self, index: usize) -> Option<(*const u8, usize)> {
        (index == 0).then_some((self.value.as_ptr(), N))
    }
}

// SAFETY: as above.
unsafe impl<const N: usize> DmaSource for &'static mut cache::DmaAligned<[u8; N]> {
    fn segment(&self, index: usize) -> Option<(*const u8, usize)> {
        (index == 0).then_some((self.value.as_ptr(), N))
    }
}

// SAFETY: as above, for each of them.
unsafe impl<const M: usize> DmaSource for [&'static [u8]; M] {
    fn segment(&self, index: usize) -> Option<(*const u8, usize)> {
        self.get(index).map(|piece| (piece.as_ptr(), piece.len()))
    }
}

// SAFETY: a unique reference, for ever, so nothing else has this memory.
unsafe impl DmaSink for &'static mut [u8] {
    fn segment_mut(&mut self, index: usize) -> Option<(*mut u8, usize)> {
        (index == 0).then_some((self.as_mut_ptr(), self.len()))
    }
}

// SAFETY: as above.
unsafe impl<const N: usize> DmaSink for &'static mut [u8; N] {
    fn segment_mut(&mut self, index: usize) -> Option<(*mut u8, usize)> {
        (index == 0).then_some((self.as_mut_ptr(), N))
    }
}

// SAFETY: as above.
unsafe impl<const N: usize> DmaSink for &'static mut cache::DmaAligned<[u8; N]> {
    fn segment_mut(&mut self, index: usize) -> Option<(*mut u8, usize)> {
        (index == 0).then_some((self.value.as_mut_ptr(), N))
    }
}

// SAFETY: as above, for each of them.
unsafe impl<const M: usize> DmaSink for [&'static mut [u8]; M] {
    fn segment_mut(&mut self, index: usize) -> Option<(*mut u8, usize)> {
        self.get_mut(index).map(|piece| (piece.as_mut_ptr(), piece.len()))
    }
}

/// A place that isn't memory, in a device's terms: a register, a FIFO. Only the size of what's
/// moved is up to the other end, which this is told when it's made.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct PeripheralPort {
    address: DeviceAddress,
    size: usize,
    adjust: Adjust,
}

impl PeripheralPort {
    /// Somewhere reads or writes are meant for, `size` bytes of them.
    ///
    /// # Safety
    /// This address on the bus, with this `adjust`, is a device's that doesn't mind being used this way, in any
    /// way that doesn't cause a device to write memory it wasn't told to, and this is the only thing
    /// using it, for as long as this exists.
    pub const unsafe fn new(address: DeviceAddress, size: usize, adjust: Adjust) -> Self {
        Self { address, size, adjust }
    }
}

// SAFETY: it's not memory, and `PeripheralPort::new` has promised what's asked here. These are what
// makes a transfer treat it as not memory.
unsafe impl DmaSource for PeripheralPort {
    fn adjust(&self) -> Adjust {
        self.adjust
    }

    fn segment(&self, index: usize) -> Option<(*const u8, usize)> {
        (index == 0).then_some((self.address as usize as *const u8, self.size))
    }

    fn sync_for_device(_address: DeviceAddress, _size: usize) -> Result<(), DmaError> {
        Ok(())
    }

    fn device_address(address: DeviceAddress) -> DeviceAddress {
        address
    }
}

// SAFETY: as above.
unsafe impl DmaSink for PeripheralPort {
    fn adjust(&self) -> Adjust {
        self.adjust
    }

    const IS_MEMORY: bool = false;

    fn segment_mut(&mut self, index: usize) -> Option<(*mut u8, usize)> {
        (index == 0).then_some((self.address as usize as *mut u8, self.size))
    }

    fn sync_for_device(_address: DeviceAddress, _size: usize) -> Result<(), DmaError> {
        Ok(())
    }

    fn device_address(address: DeviceAddress) -> DeviceAddress {
        address
    }

    fn sync_for_cpu(&mut self) {}
}

fn segments_of<S: DmaSource>(source: &S) -> Result<(Segments, usize), DmaError> {
    let mut segments = [(0, 0); MAX_BLOCKS];
    let mut count = 0;
    while let Some((address, size)) = source.segment(count) {
        *segments.get_mut(count).ok_or(Invalid::TooManyBlocks)? = (address as usize as DeviceAddress, size);
        count += 1;
    }
    Ok((segments, count))
}

fn sink_segments_of<D: DmaSink>(dest: &mut D) -> Result<(Segments, usize), DmaError> {
    let mut segments = [(0, 0); MAX_BLOCKS];
    let mut count = 0;
    while let Some((address, size)) = dest.segment_mut(count) {
        *segments.get_mut(count).ok_or(Invalid::TooManyBlocks)? = (address as usize as DeviceAddress, size);
        count += 1;
    }
    Ok((segments, count))
}

fn check_exclusive(dests: &[Segment]) -> Result<(), DmaError> {
    if dests
        .iter()
        .all(|&(address, size)| cache::dma_range_is_exclusive(address as usize as *const u8, size))
    {
        Ok(())
    } else {
        Err(DmaError::SharedCacheLine)
    }
}

/// A transfer that was never started: why, with what it was given. If a destination was got ready, that's
/// been undone, so it's as if nothing's happened.
pub struct Refused<S, D> {
    pub error: DmaError,
    pub source: S,
    pub dest: D,
    pub channel: Channel,
}

impl<S, D> core::fmt::Debug for Refused<S, D> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "Refused({:?})", self.error)
    }
}

/// What a transfer ended with: its buffers, its channel, and whether it worked. After an error or a
/// cancel, there's no knowing how much of a destination was written.
pub struct Finished<S, D> {
    pub source: S,
    pub dest: D,
    pub channel: Channel,
    pub result: Result<(), DmaError>,
}

struct Parts<S, D> {
    source: S,
    dest: D,
    channel: Channel,
}

/// A transfer in progress, owning what it's using. See the top of this module for why that's sound.
pub struct Transfer<S: DmaSource, D: DmaSink> {
    parts: Option<Parts<S, D>>,
}

/// Gets a destination back from a device, where a device that wasn't told to has nothing to give back.
fn resync<D: DmaSink>(dest: &mut D) {
    if D::IS_MEMORY {
        dest.sync_for_cpu();
    }
}

impl<S: DmaSource, D: DmaSink> Transfer<S, D> {
    fn channel(&self) -> &Channel {
        // Only taken by what uses up the `Transfer`, or by `drop`.
        &self.parts.as_ref().unwrap().channel
    }

    /// Whether it's over, one way or another. [`Transfer::wait`] won't wait if so.
    pub fn is_done(&self) -> bool {
        self.channel().is_finished()
    }

    pub fn status(&self) -> Result<Status, DmaError> {
        self.channel().controller.status(self.channel().number)
    }

    pub fn number(&self) -> u32 {
        self.channel().number
    }

    /// Stops it making progress, as [`DmaController::suspend`]. The buffers stay the device's.
    pub fn suspend(&self) -> Result<(), DmaError> {
        self.channel().controller.suspend(self.channel().number)
    }

    pub fn resume(&self) -> Result<(), DmaError> {
        self.channel().controller.resume(self.channel().number)
    }

    fn finish(mut self) -> Finished<S, D> {
        // Taken once, here, and `drop` finds nothing.
        let mut parts = self.parts.take().unwrap();
        resync(&mut parts.dest);
        let result = parts.channel.outcome();
        Finished {
            source: parts.source,
            dest: parts.dest,
            channel: parts.channel,
            result,
        }
    }

    /// Waits for it to end, and hands everything back.
    pub fn wait(self) -> Finished<S, D> {
        while !self.is_done() {
            pause();
        }
        self.finish()
    }

    /// Stops it, waits for the device to stop, and hands everything back. If it finished first,
    /// that's what it says.
    pub fn cancel(self) -> Finished<S, D> {
        self.channel().quiesce();
        self.finish()
    }
}

impl<S: DmaSource, D: DmaSink> Drop for Transfer<S, D> {
    fn drop(&mut self) {
        if let Some(parts) = &mut self.parts {
            parts.channel.quiesce();
            resync(&mut parts.dest);
        }
    }
}

/// What goes on in a [`Channel::scope`]. `'env` is what's borrowed, which outlasts it, and which
/// invariance keeps exactly as it is, as it is for `std::thread::Scope`.
pub struct Scope<'scope, 'env: 'scope> {
    channel: &'env Channel,
    finish: FinishCell,
    _scope: core::marker::PhantomData<&'scope mut &'scope ()>,
    _env: core::marker::PhantomData<&'env mut &'env ()>,
}

/// What's still to be done at the end of a scope to what the device has been writing, by the only
/// one left that has any right to look: the function that's about to give it back.
struct FinishCell(core::cell::Cell<Option<(*mut u8, usize)>>);

impl FinishCell {
    const fn new() -> Self {
        Self(core::cell::Cell::new(None))
    }

    fn set(&self, address: *mut u8, size: usize) {
        self.0.set(Some((address, size)));
    }

    /// The device has stopped, so this is the CPU's again.
    fn finish(&self) {
        if let Some((address, size)) = self.0.take() {
            // SAFETY: what was given to a device, by `Scope::start`, which has it borrowed for longer
            // than this, and the device has finished.
            let _ = unsafe { cache::dma_sync_for_cpu(address, size, DmaDirection::FromDevice) };
        }
    }
}

impl<'scope, 'env> Scope<'scope, 'env> {
    /// Starts a copy, of what can be borrowed for all of `'env`, so that it can't be touched until after
    /// the scope has ended, as it's that which sees that the device has stopped. If one's running, it
    /// has to wait.
    pub fn start(
        &'scope self,
        source: &'env [u8],
        dest: &'env mut [u8],
    ) -> Result<ScopedTransfer<'scope, 'env>, DmaError> {
        self.start_with(source, dest, &Options::new())
    }

    pub fn start_with(
        &'scope self,
        source: &'env [u8],
        dest: &'env mut [u8],
        options: &Options,
    ) -> Result<ScopedTransfer<'scope, 'env>, DmaError> {
        // Whatever's in here for the last one is finished, as whatever follows can't be until it has.
        self.channel.wait_until_idle();
        self.finish.finish();
        check_exclusive(&[(dest.as_ptr() as usize as DeviceAddress, dest.len())])?;
        cache::dma_sync_for_device(source.as_ptr(), source.len(), DmaDirection::ToDevice)
            .map_err(|_| DmaError::SharedCacheLine)?;
        cache::dma_sync_for_device(dest.as_ptr(), dest.len(), DmaDirection::FromDevice)
            .map_err(|_| DmaError::SharedCacheLine)?;
        let sources = [(device_address(source.as_ptr() as usize), source.len())];
        let dests = [(device_address(dest.as_ptr() as usize), dest.len())];
        self.finish.set(dest.as_mut_ptr(), dest.len());
        let begun = self.channel.begin(
            Direction::MemoryToMemory,
            &sources,
            &dests,
            (Adjust::Increment, Adjust::Increment),
            options,
        );
        if let Err(error) = begun {
            self.finish.finish();
            return Err(error);
        }
        Ok(ScopedTransfer { scope: self })
    }
}

/// A copy going on in a [`Scope`]. Dropping it cancels it, for what that's worth, as the scope would.
pub struct ScopedTransfer<'scope, 'env> {
    scope: &'scope Scope<'scope, 'env>,
}

impl ScopedTransfer<'_, '_> {
    pub fn is_done(&self) -> bool {
        self.scope.channel.is_finished()
    }

    pub fn status(&self) -> Result<Status, DmaError> {
        self.scope.channel.controller.status(self.scope.channel.number)
    }

    /// Waits for it to end, and says how. Its buffers are for the end of the scope to give back.
    pub fn wait(self) -> Result<(), DmaError> {
        while !self.is_done() {
            pause();
        }
        let result = self.scope.channel.outcome();
        core::mem::forget(self);
        result
    }

    /// Stops it, and waits for the device to stop.
    pub fn cancel(self) -> Result<(), DmaError> {
        self.scope.channel.quiesce();
        let result = self.scope.channel.outcome();
        core::mem::forget(self);
        result
    }
}

impl Drop for ScopedTransfer<'_, '_> {
    fn drop(&mut self) {
        self.scope.channel.quiesce();
    }
}

#[cfg(CONFIG_DMA_PL08X)]
macro_rules! connect_pl08x {
    ($node:ident) => {
        $crate::irq_connect_shared!(
            hermes_dt::nodes::$node,
            hermes_drivers::dma::pl08x::$node::interrupt,
            0
        );
    };
}

#[cfg(CONFIG_DMA_PL08X)]
hermes_dt::dt_foreach_okay_arm_pl08x!(connect_pl08x);

/// A controller's lines, one for each number after its first.
#[cfg(any(CONFIG_DMA_PL330, CONFIG_DMA_ZDMA, CONFIG_DMA_PDMA))]
macro_rules! connect_lines {
    ($node:ident, $handler:path, $($arg:literal $line:ident $priority:ident),+ $(,)?) => {
        $(
            $crate::irq_connect_shared!(
                line = hermes_dt::nodes::$node::$line,
                priority = hermes_dt::nodes::$node::$priority,
                $handler,
                $arg
            );
        )+
    };
}

#[cfg(CONFIG_DMA_PL330)]
macro_rules! connect_pl330 {
    ($node:ident) => {
        $crate::irq_connect_shared!(hermes_dt::nodes::$node, hermes_drivers::dma::pl330::$node::abort, 0);
        connect_lines!(
            $node,
            hermes_drivers::dma::pl330::$node::event,
            0 IRQ_1 IRQ_PRIORITY_1,
            1 IRQ_2 IRQ_PRIORITY_2,
            2 IRQ_3 IRQ_PRIORITY_3,
            3 IRQ_4 IRQ_PRIORITY_4,
            4 IRQ_5 IRQ_PRIORITY_5,
            5 IRQ_6 IRQ_PRIORITY_6,
            6 IRQ_7 IRQ_PRIORITY_7,
            7 IRQ_8 IRQ_PRIORITY_8,
        );
    };
}

#[cfg(CONFIG_DMA_PL330)]
hermes_dt::dt_foreach_okay_arm_pl330!(connect_pl330);

#[cfg(CONFIG_DMA_ZDMA)]
macro_rules! connect_zdma {
    ($node:ident) => {
        connect_lines!(
            $node,
            hermes_drivers::dma::zdma::$node::interrupt,
            0 IRQ IRQ_PRIORITY,
            1 IRQ_1 IRQ_PRIORITY_1,
            2 IRQ_2 IRQ_PRIORITY_2,
            3 IRQ_3 IRQ_PRIORITY_3,
            4 IRQ_4 IRQ_PRIORITY_4,
            5 IRQ_5 IRQ_PRIORITY_5,
            6 IRQ_6 IRQ_PRIORITY_6,
            7 IRQ_7 IRQ_PRIORITY_7,
        );
    };
}

#[cfg(CONFIG_DMA_ZDMA)]
hermes_dt::dt_foreach_okay_xlnx_zynqmp_dma_1_0!(connect_zdma);

#[cfg(CONFIG_DMA_PDMA)]
macro_rules! connect_pdma {
    ($node:ident) => {
        connect_lines!(
            $node,
            hermes_drivers::dma::pdma::$node::interrupt,
            0 IRQ IRQ_PRIORITY,
            0 IRQ_1 IRQ_PRIORITY_1,
            1 IRQ_2 IRQ_PRIORITY_2,
            1 IRQ_3 IRQ_PRIORITY_3,
            2 IRQ_4 IRQ_PRIORITY_4,
            2 IRQ_5 IRQ_PRIORITY_5,
            3 IRQ_6 IRQ_PRIORITY_6,
            3 IRQ_7 IRQ_PRIORITY_7,
        );
    };
}

#[cfg(CONFIG_DMA_PDMA)]
hermes_dt::dt_foreach_okay_sifive_fu540_c000_pdma!(connect_pdma);

#[cfg(CONFIG_DMA_EDU)]
macro_rules! connect_edu {
    ($node:ident) => {
        $crate::irq_connect_shared!(
            hermes_dt::nodes::$node,
            hermes_drivers::dma::edu::$node::interrupt,
            0
        );
    };
}

#[cfg(CONFIG_DMA_EDU)]
hermes_dt::dt_foreach_okay_hermes_edu_pci!(connect_edu);

#[cfg(CONFIG_DMA_EMUL)]
mod emul_worker {
    use crate::sync::Semaphore;
    use crate::time::Timeout;

    static WORK: Semaphore = Semaphore::new(0, 1);

    fn wake() {
        WORK.give();
    }

    /// Sees to everything simulated, and sleeps when there's nothing to see to. A controller holding
    /// on to something for a test is told to let go, which is something to see to.
    fn worker() {
        loop {
            if hermes_drivers::dma::emul::step_all() {
                crate::thread::yield_now();
            } else {
                let _ = WORK.take(Timeout::Forever);
            }
        }
    }

    crate::thread!(
        THREAD,
        stack = hermes_config::DMA_EMUL_WORKER_STACK_SIZE as usize,
        priority = hermes_config::DMA_EMUL_WORKER_PRIORITY as u8,
        worker
    );

    fn start() -> Result<(), i32> {
        hermes_drivers::dma::emul::set_wake(wake);
        THREAD.start();
        Ok(())
    }

    hermes_kcore::sys_init!(start, Application, 0);
}
