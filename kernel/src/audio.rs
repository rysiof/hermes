//! Sound, as Zephyr's I2S API: find a device by its devicetree label, configure a direction, write blocks
//! ahead of it, trigger it, and drain it.
//!
//! ```ignore
//! let sound = hermes::audio::get("sound0").unwrap();
//! sound.configure(Direction::Tx, &Config { format: Format::S16, channels: 2, rate: 48_000, block_size: 1920, timeout_ms: 100 })?;
//! sound.write(&block)?;                        // waits for room, up to the timeout
//! sound.trigger(Direction::Tx, Trigger::Start)?;
//! for block in blocks { sound.write(block)?; }
//! sound.drain(Direction::Tx, 1000)?;           // until the last one's played
//! ```
//!
//! A write copies its block into one of the device's slots, which is Zephyr's memory slab, and waits for one
//! to be free if none is: woken by the device's interrupt, for one that has one, or for one that hasn't, such
//! as the emulated device, by a kernel timer every block's time. Volume and mute are Zephyr's audio codec
//! properties, on the device itself, applied to the samples as they're copied.
//!
//! Each block is stamped as it's queued, by the cycle counter, so a direction's statistics say how long the
//! device took to be done with them: [`Sound::latency_us`]. Under QEMU that's QEMU's timing, which is the
//! host's, and isn't what a real device would do.

use crate::lock::{KCell, KernelGuard};
use crate::sync::Semaphore;
use crate::sync::Timer;
use crate::time::{self, Timeout};
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};
#[cfg(not(target_has_atomic = "ptr"))]
use hermes_arch_api::atomic::*;
use hermes_drivers::audio::AudioRef;
pub use hermes_kcore::audio::codec::{Channel, CodecError, Property};
pub use hermes_kcore::audio::{AudioError, Config, Direction, Events, Format, I2s, State, Stats, Trigger};
use hermes_kcore::irq::IrqClaim;

/// How many sound devices can be in use at once.
pub const MAX_DEVICES: usize = 2;

/// A timeout that never ends, as Zephyr's `SYS_FOREVER_MS`.
pub const FOREVER_MS: u32 = u32::MAX;

/// Counts of what's been given and not yet waited for are kept to this, as more says nothing more.
const WAKEUPS: u32 = 64;

struct Context {
    device: KCell<Option<AudioRef>>,
    room: Semaphore,
    data: Semaphore,
    changed: Semaphore,
    timer: Timer,
    /// Driven by its interrupt rather than the timer.
    by_interrupt: AtomicBool,
    interrupts: AtomicU32,
}

impl Context {
    const fn new(expiry: fn()) -> Self {
        Self {
            device: KCell::new(None),
            room: Semaphore::new(0, WAKEUPS),
            data: Semaphore::new(0, WAKEUPS),
            changed: Semaphore::new(0, WAKEUPS),
            timer: Timer::new(Some(expiry)),
            by_interrupt: AtomicBool::new(false),
            interrupts: AtomicU32::new(0),
        }
    }

    fn device(&self) -> Option<AudioRef> {
        let mut guard = KernelGuard::lock();
        *self.device.get(&mut guard.token)
    }
}

static CONTEXTS: [Context; MAX_DEVICES] = [Context::new(tick::<0>), Context::new(tick::<1>)];

/// The cycle counter, made 64 bits on boards where it's 32: a wrap is noticed by the next reading being
/// smaller, which needs one at least every wrap, a few seconds at most. Each block is read at least twice.
static CLOCK: KCell<(u64, u64)> = KCell::new((0, 0));

fn now() -> u64 {
    let (raw, mask) = crate::timing::counter_masked();
    if mask == u64::MAX {
        return raw;
    }
    let mut guard = KernelGuard::lock();
    let clock = CLOCK.get(&mut guard.token);
    if raw < clock.0 {
        clock.1 += mask + 1;
    }
    clock.0 = raw;
    clock.1 + raw
}

/// Hands on what the device did, to whoever's waiting.
fn service(index: usize) -> Events {
    let context = &CONTEXTS[index];
    let Some(device) = context.device() else {
        return Events::default();
    };
    let events = device.service(now());
    for _ in 0..events.tx_done.min(WAKEUPS) {
        context.room.give();
    }
    for _ in 0..events.rx_ready.min(WAKEUPS) {
        context.data.give();
    }
    if events.state_changed {
        context.changed.give();
    }
    events
}

fn tick<const INDEX: usize>() {
    service(INDEX);
}

fn on_interrupt(index: usize) -> IrqClaim {
    let events = service(index);
    if events.claimed {
        CONTEXTS[index].interrupts.fetch_add(1, Ordering::Relaxed);
        IrqClaim::Handled
    } else {
        IrqClaim::NotMine
    }
}

/// A sound device in use.
#[derive(Clone, Copy)]
pub struct Sound {
    device: AudioRef,
    index: usize,
}

/// What's labelled this in the devicetree, if it's started. The first time, a device with an interrupt
/// has it connected.
pub fn get(name: &str) -> Option<Sound> {
    let device = crate::device::get(name)?;
    if !device.is_ready() {
        return None;
    }
    let api = *device.api::<AudioRef>()?;
    let (index, new) = {
        let mut guard = KernelGuard::lock();
        let found = CONTEXTS.iter().position(|context| {
            context
                .device
                .get(&mut guard.token)
                .is_some_and(|d| core::ptr::addr_eq(d as *const dyn I2s, api as *const dyn I2s))
        });
        match found {
            Some(index) => (index, false),
            None => {
                let index = CONTEXTS
                    .iter()
                    .position(|context| context.device.get(&mut guard.token).is_none())?;
                *CONTEXTS[index].device.get(&mut guard.token) = Some(api);
                (index, true)
            }
        }
    };
    if new
        && let Some((line, priority)) = api.interrupt()
        && crate::irq::connect_shared(line, priority, on_interrupt, index).is_ok()
    {
        CONTEXTS[index].by_interrupt.store(true, Ordering::Relaxed);
    }
    Some(Sound { device: api, index })
}

impl Sound {
    fn context(&self) -> &'static Context {
        &CONTEXTS[self.index]
    }

    /// The driver underneath, for what's particular to it.
    pub fn device(&self) -> AudioRef {
        self.device
    }

    /// Whether it's woken by its interrupt, rather than by the kernel's timer.
    pub fn by_interrupt(&self) -> bool {
        self.context().by_interrupt.load(Ordering::Relaxed)
    }

    /// How many of its interrupts there have been.
    pub fn interrupts(&self) -> u32 {
        self.context().interrupts.load(Ordering::Relaxed)
    }

    /// Zephyr's `i2s_configure`. A device without an interrupt is looked at every block's time from then on,
    /// to the nearest millisecond, at least one.
    pub fn configure(&self, direction: Direction, config: &Config) -> Result<(), AudioError> {
        self.device.configure(direction, config)?;
        if !self.by_interrupt() && config.rate != 0 {
            let period = (config.block_us() / 1000).max(1);
            self.context()
                .timer
                .start(period, period)
                .map_err(|_| AudioError::Busy)?;
        }
        Ok(())
    }

    pub fn config(&self, direction: Direction) -> Option<Config> {
        self.device.config(direction)
    }

    pub fn state(&self, direction: Direction) -> State {
        self.device.state(direction)
    }

    pub fn stats(&self, direction: Direction) -> Stats {
        self.device.stats(direction)
    }

    /// Zephyr's `i2s_trigger`.
    pub fn trigger(&self, direction: Direction, trigger: Trigger) -> Result<(), AudioError> {
        self.device.trigger(direction, trigger, now())
    }

    /// Tries `attempt` until it isn't `Full`, waiting on `wakeup` in between, for up to `timeout_ms`.
    fn wait<R>(
        &self,
        wakeup: &'static Semaphore,
        timeout_ms: u32,
        mut attempt: impl FnMut() -> Result<R, AudioError>,
    ) -> Result<R, AudioError> {
        let deadline = (timeout_ms != FOREVER_MS).then(|| time::now() + time::millis_to_ticks(timeout_ms.into()));
        loop {
            match attempt() {
                Err(AudioError::Full) => {}
                other => return other,
            }
            let wait = match deadline {
                None => Timeout::Forever,
                Some(deadline) => {
                    let now = time::now();
                    if now >= deadline {
                        return Err(AudioError::Timeout);
                    }
                    Timeout::Ticks(deadline - now)
                }
            };
            // Woken or not, it's tried once more, and only then is the time looked at.
            let _ = wakeup.take(wait);
        }
    }

    /// Zephyr's `i2s_buf_write`: copies a block in to be sent, waiting up to the configured timeout for a slot.
    pub fn write(&self, block: &[u8]) -> Result<(), AudioError> {
        let timeout = self.config(Direction::Tx).map_or(0, |c| c.timeout_ms);
        self.wait(&self.context().room, timeout, || self.device.write(block, now()))
    }

    /// Zephyr's `i2s_buf_read`: the oldest block received, waiting up to the configured timeout for one.
    pub fn read(&self, out: &mut [u8]) -> Result<usize, AudioError> {
        let timeout = self.config(Direction::Rx).map_or(0, |c| c.timeout_ms);
        self.wait(&self.context().data, timeout, || self.device.read(out, now()))
    }

    /// Waits for a direction to stop being in `state`, as after a drain or a stop, up to `timeout_ms`.
    pub fn wait_while(&self, direction: Direction, state: State, timeout_ms: u32) -> Result<State, AudioError> {
        self.wait(&self.context().changed, timeout_ms, || match self.state(direction) {
            now if now == state => Err(AudioError::Full),
            now => Ok(now),
        })
    }

    /// Drains a direction and waits for it to finish, Zephyr's `I2S_TRIGGER_DRAIN` with the wait that
    /// usually follows it. Ends `Ready`, or `Error` if the device failed meanwhile.
    pub fn drain(&self, direction: Direction, timeout_ms: u32) -> Result<State, AudioError> {
        self.trigger(direction, Trigger::Drain)?;
        self.wait_while(direction, State::Stopping, timeout_ms)
    }

    /// The latency of the blocks so far, least, mean and most, in microseconds.
    pub fn latency_us(&self, direction: Direction) -> (u64, u64, u64) {
        let stats = self.stats(direction);
        let us = |cycles: u64| crate::timing::cycles_to_nanoseconds(cycles) / 1000;
        (us(stats.latency_min), us(stats.latency_mean()), us(stats.latency_max))
    }

    /// Zephyr's `audio_codec_set_property`, taking effect at `apply_properties`.
    pub fn set_property(&self, property: Property, channel: Channel) -> Result<(), CodecError> {
        self.device.set_property(property, channel)
    }

    /// Zephyr's `audio_codec_apply_properties`.
    pub fn apply_properties(&self) {
        self.device.apply_properties();
    }
}
