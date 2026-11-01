//! A DMA controller in software, like Zephyr's `dma_emul`, for every board. Its "device" is a thread
//! the kernel runs, moving bytes between addresses, a little at a time and with no regard for
//! a CPU's caches, the same as a real one. On `native_sim` that's what makes it a real test of cache
//! maintenance: what it reads and writes is memory, on the far side of `hermes_kcore::cache::model`.
//!
//! It runs callbacks from its thread, not an interrupt, as Zephyr's does. Being software, it can stop half way
//! when it's told to, which QEMU's models can't be got to do, and it can be told to fail.

use super::{Controller, Hardware};
use crate::bus::IrqCell;
use hermes_kcore::dma::{Adjust, Block, Capabilities, DeviceAddress, DmaError, Setup};

/// Addresses below this are taken as null, so that a fault at one can be tried on any board.
const NOTHING_THERE: DeviceAddress = 4096;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Run {
    Idle,
    Active,
    /// Asked to stop. It's only idle once whatever's moving has finished moving.
    Stopping,
}

#[derive(Clone, Copy)]
struct Motion {
    run: Run,
    /// The thread is copying, and nothing's to change until it's finished.
    moving: bool,
    /// The thread's on its way to telling a callback something. It can't be interrupted, as an
    /// interrupt handler can't, but it can be preempted: whoever stopped this has to know it's coming.
    telling: bool,
    source: DeviceAddress,
    dest: DeviceAddress,
    source_adjust: Adjust,
    dest_adjust: Adjust,
    unit: usize,
    left: usize,
    moved: u64,
    /// It's to wait for this many more bytes' worth of permission. A test's way of having something in
    /// progress for as long as it wants.
    hold_after: Option<u64>,
    fail_after: Option<(u64, DmaError)>,
}

const IDLE: Motion = Motion {
    run: Run::Idle,
    moving: false,
    telling: false,
    source: 0,
    dest: 0,
    source_adjust: Adjust::Increment,
    dest_adjust: Adjust::Increment,
    unit: 1,
    left: 0,
    moved: 0,
    hold_after: None,
    fail_after: None,
};

fn next(address: DeviceAddress, adjust: Adjust, by: usize) -> DeviceAddress {
    match adjust {
        Adjust::Increment => address + by as u64,
        Adjust::Decrement => address - by as u64,
        Adjust::Fixed => address,
    }
}

/// Moves it, a data unit at a time, as a bus would, in whichever direction it's told.
///
/// # Safety
/// It's what `DmaController::configure` was told is safe to do.
unsafe fn copy(motion: &Motion, size: usize) {
    let mut source = motion.source;
    let mut dest = motion.dest;
    let mut done = 0;
    while done < size {
        match motion.unit {
            // SAFETY: as this function's own, and `Capabilities::check` has seen to the alignment.
            2 => unsafe { (dest as usize as *mut u16).write_volatile((source as usize as *const u16).read_volatile()) },
            // SAFETY: as above.
            4 => unsafe { (dest as usize as *mut u32).write_volatile((source as usize as *const u32).read_volatile()) },
            // SAFETY: as above.
            _ => unsafe { (dest as usize as *mut u8).write_volatile((source as usize as *const u8).read_volatile()) },
        }
        source = next(source, motion.source_adjust, motion.unit);
        dest = next(dest, motion.dest_adjust, motion.unit);
        done += motion.unit;
    }
}

/// The registers it would have.
pub struct Engine<const CHANNELS: usize> {
    motions: IrqCell<[Motion; CHANNELS]>,
    chunk: usize,
    wake: IrqCell<Option<fn()>>,
}

impl<const CHANNELS: usize> Engine<CHANNELS> {
    pub const fn new(chunk: usize) -> Self {
        Self {
            motions: IrqCell::new([IDLE; CHANNELS]),
            chunk,
            wake: IrqCell::new(None),
        }
    }

    /// Who to tell when there's something to do.
    pub fn set_wake(&self, wake: fn()) {
        self.wake.with(|slot| *slot = Some(wake));
    }

    /// Stops moving after this many more bytes of this channel's next block, until told otherwise.
    /// Set before starting it, and it can be moved on later. It goes on past that with [`Engine::let_go`].
    pub fn hold_after(&self, channel: u32, bytes: u64) {
        self.motions
            .with(|motions| motions[channel as usize].hold_after = Some(bytes));
    }

    pub fn let_go(&self, channel: u32) {
        self.motions.with(|motions| motions[channel as usize].hold_after = None);
        self.tell_worker();
    }

    /// Fails with this after this many more bytes of this channel's next block.
    pub fn fail_after(&self, channel: u32, bytes: u64, error: DmaError) {
        self.motions
            .with(|motions| motions[channel as usize].fail_after = Some((bytes, error)));
    }

    /// Whether it may still touch memory, as a test sees it.
    pub fn is_busy_now(&self, channel: u32) -> bool {
        self.is_busy(channel)
    }

    /// Bytes moved since its current block started.
    pub fn moved(&self, channel: u32) -> u64 {
        self.motions.with(|motions| motions[channel as usize].moved)
    }

    fn tell_worker(&self) {
        if let Some(wake) = self.wake.with(|slot| *slot) {
            wake();
        }
    }

    /// Moves a little of what this channel has to move. What came of it, if it finished or failed.
    fn step_channel(&self, channel: usize) -> (bool, Option<Result<(), DmaError>>) {
        // Decide how much to do, and let everyone know it's being done.
        let plan = self.motions.with(|motions| {
            let motion = &mut motions[channel];
            match motion.run {
                Run::Idle => None,
                Run::Stopping => {
                    motion.run = Run::Idle;
                    motion.moving = false;
                    None
                }
                Run::Active => {
                    let mut size = motion.left.min(self.chunk);
                    if let Some(limit) = motion.hold_after {
                        size = size.min(limit.saturating_sub(motion.moved) as usize);
                    }
                    if let Some((limit, _)) = motion.fail_after {
                        size = size.min(limit.saturating_sub(motion.moved) as usize);
                    }
                    // Whole units, always at least one, or nothing at all if it's being held.
                    size -= size % motion.unit;
                    if size == 0 && motion.fail_after.is_none_or(|(limit, _)| limit > motion.moved) {
                        return None;
                    }
                    motion.moving = true;
                    Some((*motion, size))
                }
            }
        });
        let Some((motion, size)) = plan else {
            return (false, None);
        };
        let lowest = motion.source.min(motion.dest);
        let fault = lowest < NOTHING_THERE;
        if size > 0 && !fault {
            // SAFETY: what it was told to do, in `configure`. Nothing here lets anyone think it's
            // finished, as `moving` says it hasn't.
            unsafe { copy(&motion, size) };
        }
        let outcome = self.motions.with(|motions| {
            let motion = &mut motions[channel];
            motion.moving = false;
            if motion.run == Run::Stopping {
                motion.run = Run::Idle;
                return None;
            }
            if fault {
                motion.run = Run::Idle;
                motion.moved = 0;
                motion.telling = true;
                return Some(Err(DmaError::Bus));
            }
            motion.source = next(motion.source, motion.source_adjust, size);
            motion.dest = next(motion.dest, motion.dest_adjust, size);
            motion.left -= size;
            motion.moved += size as u64;
            if let Some((limit, error)) = motion.fail_after
                && motion.moved >= limit
            {
                motion.fail_after = None;
                motion.run = Run::Idle;
                motion.telling = true;
                return Some(Err(error));
            }
            if motion.left == 0 {
                motion.run = Run::Idle;
                motion.hold_after = None;
                motion.telling = true;
                return Some(Ok(()));
            }
            None
        });
        (true, outcome)
    }
}

impl<const CHANNELS: usize> Hardware for Engine<CHANNELS> {
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            channels: CHANNELS as u32,
            max_blocks: usize::MAX,
            max_block_size: u64::from(u32::MAX),
            data_sizes: 0b111,
            max_burst: 256,
            burst_powers_of_two: false,
            directions: Capabilities::ALL_DIRECTIONS,
            fixed: true,
            decrement: true,
            equal_sizes: true,
            address_limit: 0,
            slots: 32,
            hardware_chain: false,
            suspends_chain: false,
        }
    }

    fn start_block(&self, channel: u32, setup: &Setup, block: &Block) -> Result<(), DmaError> {
        self.motions.with(|motions| {
            let motion = &mut motions[channel as usize];
            motion.run = Run::Active;
            motion.moving = false;
            motion.source = block.source;
            motion.dest = block.dest;
            motion.source_adjust = block.source_adjust;
            motion.dest_adjust = block.dest_adjust;
            motion.unit = usize::from(setup.source_data_size);
            motion.left = block.size;
            motion.moved = 0;
        });
        Ok(())
    }

    fn stop(&self, channel: u32) {
        self.motions.with(|motions| {
            let motion = &mut motions[channel as usize];
            motion.hold_after = None;
            motion.fail_after = None;
            if motion.run == Run::Active {
                motion.run = Run::Stopping;
            }
        });
    }

    fn is_busy(&self, channel: u32) -> bool {
        self.motions.with(|motions| {
            let motion = &motions[channel as usize];
            motion.run != Run::Idle || motion.telling
        })
    }

    fn can_start(&self, channel: u32) -> bool {
        self.motions.with(|motions| motions[channel as usize].run == Run::Idle)
    }

    fn remaining(&self, channel: u32) -> Option<u64> {
        Some(self.motions.with(|motions| motions[channel as usize].left as u64))
    }

    fn kick(&self) {
        self.tell_worker();
    }
}

impl<const CHANNELS: usize> Controller<Engine<CHANNELS>, CHANNELS> {
    /// What the thread does: a little on each channel. False if it hasn't moved anything.
    pub fn step(&self) -> bool {
        let mut progress = false;
        for channel in 0..CHANNELS {
            let (moved, outcome) = self.hardware().step_channel(channel);
            progress |= moved;
            match outcome {
                Some(Ok(())) => self.on_done(channel as u32),
                Some(Err(error)) => self.on_error(channel as u32, error),
                None => continue,
            }
            self.hardware().motions.with(|motions| motions[channel].telling = false);
        }
        // Something's waiting to be told it's stopped, or was just started by a callback.
        progress
            || self
                .hardware()
                .motions
                .with(|motions| motions.iter().any(|motion| motion.run == Run::Stopping))
    }
}

macro_rules! define_emul {
    ($node:ident) => {
        pub mod $node {
            use super::*;
            use crate::dma::DmaRef;
            use hermes_kcore::device::Device;

            const CHANNELS: usize = hermes_dt::nodes::$node::DMA_CHANNELS as usize;

            pub static CONTROLLER: Controller<Engine<CHANNELS>, CHANNELS> =
                Controller::new(Engine::new(hermes_dt::nodes::$node::CHUNK_SIZE as usize));
            static API: DmaRef = &CONTROLLER;

            fn init(_device: &'static Device) -> Result<(), i32> {
                Ok(())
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

hermes_dt::dt_foreach_okay_hermes_dma_emul!(define_emul);

/// One pass over every simulated controller, for the kernel's thread. False if there's no reason to
/// do another until something changes.
pub fn step_all() -> bool {
    let mut progress = false;
    macro_rules! step {
        ($node:ident) => {
            progress |= $node::CONTROLLER.step();
        };
    }
    hermes_dt::dt_foreach_okay_hermes_dma_emul!(step);
    progress
}

/// Tells every simulated controller who to tell when there's something to do.
pub fn set_wake(wake: fn()) {
    macro_rules! set {
        ($node:ident) => {
            $node::CONTROLLER.hardware().set_wake(wake);
        };
    }
    hermes_dt::dt_foreach_okay_hermes_dma_emul!(set);
}
