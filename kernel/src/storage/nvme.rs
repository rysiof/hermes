//! NVMe disks, as Zephyr's `drivers/disk/nvme`: the board's controller, started the first time it's asked
//! for, and each of its namespaces of 512-byte blocks a [`BlockDevice`].
//!
//! A command waits for its completion by sleeping on the controller's interrupt for a tick at most between
//! looks, or with no interrupt by letting anything else run, for `NVME_REQUEST_TIMEOUT` seconds, each
//! command its own. With INTx the handler first looks whether either completion queue has something new, as
//! the line may be another device's, then masks vector 0, which takes the line down, and whoever's waiting
//! unmasks it before it sleeps again; a message is never shared, and needs neither. Its MSI-X entry stays
//! masked unless its handler's connected.
//!
//! ```ignore
//! hermes::fs::mount("nvme", hermes::storage::nvme::disk(1)?)?;
//! ```

use crate::sync::{Locked, Semaphore};
use crate::thread;
use crate::time::{self, Timeout};
use core::sync::atomic::{AtomicU32, Ordering};
use hermes_drivers::bus::{IrqCell, Mmio};
use hermes_drivers::ethernet::dma::Memory;
pub use hermes_drivers::storage::nvme::Mode;
use hermes_drivers::storage::nvme::{self as hw, Controller};
use hermes_kcore::irq::IrqClaim;
use hermes_kcore::regs::Regs;
use hermes_kcore::storage::nvme::{Deadline, Wait, completion_pending, reg};
use hermes_kcore::storage::{BlockDevice, StorageError};

pub use hermes_kcore::storage::nvme::{Identity, Namespace};

const TIMEOUT_MS: u64 = hermes_config::NVME_REQUEST_TIMEOUT as u64 * 1000;
/// Vector 0's bit in INTMS and INTMC.
const VECTOR_0: u32 = 1;

static EVENTS: Semaphore = Semaphore::new(0, 1_000_000);
static INTERRUPTS: AtomicU32 = AtomicU32::new(0);
/// Waits that ended because the interrupt woke them, not by their tick running out.
static WAKES: AtomicU32 = AtomicU32::new(0);
/// What the interrupt handler needs, set once before the line's connected: the registers, how it comes, and
/// the controller's memory, which it only reads.
static HANDLER: IrqCell<Option<(Mmio, Mode)>> = IrqCell::new(None);
static MEMORY: IrqCell<Option<Memory>> = IrqCell::new(None);

struct Open {
    nvme: Controller,
    mmio: Mmio,
    mode: Mode,
    connected: bool,
}

enum State {
    Unopened,
    Open(Open),
    Failed(StorageError),
}

static STATE: Locked<State> = Locked::new(State::Unopened);

fn on_interrupt(_arg: usize) -> IrqClaim {
    let Some((mut mmio, mode)) = HANDLER.with(|handler| *handler) else {
        return IrqClaim::NotMine;
    };
    if mode == Mode::Intx {
        // A shared line: it's this controller's only if a completion's waiting.
        if !MEMORY.with(|memory| memory.as_ref().is_some_and(completion_pending)) {
            return IrqClaim::NotMine;
        }
        // The line stays up while a completion queue has something in it, which only whoever's waiting
        // takes, so it's masked until then.
        mmio.write(reg::INTMS, VECTOR_0);
    }
    INTERRUPTS.fetch_add(1, Ordering::Relaxed);
    EVENTS.give();
    IrqClaim::Handled
}

/// Says whether to go on waiting, each command for `NVME_REQUEST_TIMEOUT` from its start: between looks it
/// sleeps until the controller's interrupt, or for a tick, or with no interrupt lets anything else run.
struct Waiter {
    mmio: Mmio,
    mode: Mode,
    connected: bool,
    deadline: Deadline,
}

fn waiter(mmio: Mmio, mode: Mode, connected: bool) -> Waiter {
    Waiter {
        mmio,
        mode,
        connected,
        deadline: Deadline::new(TIMEOUT_MS, time::uptime_millis()),
    }
}

impl Wait for Waiter {
    fn begin(&mut self) {
        self.deadline.begin(time::uptime_millis());
    }

    fn wait(&mut self) -> bool {
        if self.deadline.passed(time::uptime_millis()) {
            return false;
        }
        if self.connected {
            if self.mode == Mode::Intx {
                self.mmio.write(reg::INTMC, VECTOR_0);
            }
            if EVENTS.take(Timeout::from_millis(1)).is_ok() {
                WAKES.fetch_add(1, Ordering::Relaxed);
            }
        } else {
            thread::yield_now();
        }
        true
    }
}

fn open() -> Result<Open, StorageError> {
    let found = hw::open()?;
    HANDLER.with(|handler| *handler = Some((found.mmio, found.mode)));
    MEMORY.with(|memory| *memory = Some(found.memory.alias()));
    let connected = found.mode != Mode::None
        && crate::irq::connect_shared(found.interrupt.0, found.interrupt.1, on_interrupt, 0).is_ok();
    if connected {
        // Only now that something takes it.
        found.unmask();
    } else if found.mode == Mode::Intx {
        let mut mmio = found.mmio;
        mmio.write(reg::INTMS, VECTOR_0);
    }
    let mut open = Open {
        nvme: found.controller,
        mmio: found.mmio,
        mode: found.mode,
        connected,
    };
    let mut wait = waiter(open.mmio, open.mode, connected);
    open.nvme
        .start(connected, hermes_config::NVME_MAX_NAMESPACES as usize, &mut wait)?;
    Ok(open)
}

/// Starts the controller out of line, as what it builds is big.
#[inline(never)]
fn start(state: &mut State) {
    *state = match open() {
        Ok(open) => State::Open(open),
        Err(error) => State::Failed(error),
    };
}

fn with<R>(f: impl FnOnce(&mut Controller, &mut dyn Wait) -> Result<R, StorageError>) -> Result<R, StorageError> {
    let mut state = STATE.lock(Timeout::Forever).map_err(|_| StorageError::Busy)?;
    if let State::Unopened = *state {
        start(&mut state);
    }
    match &mut *state {
        State::Open(open) => {
            let mut wait = waiter(open.mmio, open.mode, open.connected);
            f(&mut open.nvme, &mut wait)
        }
        State::Failed(error) => Err(*error),
        State::Unopened => Err(StorageError::NoDevice),
    }
}

/// What the controller says it is.
pub fn identity() -> Result<Identity, StorageError> {
    with(|nvme, _| nvme.identity().ok_or(StorageError::NoDevice))
}

/// Its active namespaces, as many as `NVME_MAX_NAMESPACES` keeps.
pub fn namespaces() -> Result<super::Vec<Namespace>, StorageError> {
    with(|nvme, _| Ok(nvme.namespaces().to_vec()))
}

/// How its interrupt's getting on.
#[derive(Clone, Copy, Debug)]
pub struct Interrupts {
    pub connected: bool,
    pub mode: Option<Mode>,
    /// How many its handler has claimed.
    pub count: u32,
    /// How many waits it ended, rather than their tick running out.
    pub wakes: u32,
}

pub fn interrupts() -> Interrupts {
    let (connected, mode) = match STATE.lock(Timeout::Forever).as_deref() {
        Ok(State::Open(open)) => (open.connected, Some(open.mode)),
        _ => (false, None),
    };
    Interrupts {
        connected,
        mode,
        count: INTERRUPTS.load(Ordering::Relaxed),
        wakes: WAKES.load(Ordering::Relaxed),
    }
}

/// How many I/O queue pairs it's given, by an admin command that changes nothing.
pub fn queue_pairs() -> Result<(u16, u16), StorageError> {
    with(|nvme, wait| nvme.queue_pairs(wait))
}

/// Completions passed over, for commands already given up on.
pub fn stale() -> Result<u32, StorageError> {
    with(|nvme, _| Ok(nvme.stale()))
}

/// A namespace of 512-byte blocks, as a disk.
pub fn disk(nsid: u32) -> Result<NvmeDisk, StorageError> {
    let namespace = with(|nvme, _| nvme.namespace(nsid).ok_or(StorageError::NoDevice))?;
    if namespace.block_size as usize != hermes_kcore::storage::SECTOR_SIZE {
        return Err(StorageError::Unsupported);
    }
    Ok(NvmeDisk {
        nsid,
        blocks: namespace.blocks,
    })
}

/// A namespace. Any number can be open, and they take turns at the controller.
pub struct NvmeDisk {
    nsid: u32,
    blocks: u64,
}

impl NvmeDisk {
    pub fn nsid(&self) -> u32 {
        self.nsid
    }
}

impl BlockDevice for NvmeDisk {
    fn sector_count(&self) -> u64 {
        self.blocks
    }

    fn read(&mut self, sector: u64, buffer: &mut [u8]) -> Result<(), StorageError> {
        with(|nvme, wait| nvme.read(self.nsid, sector, buffer, wait))
    }

    fn write(&mut self, sector: u64, data: &[u8]) -> Result<(), StorageError> {
        with(|nvme, wait| nvme.write(self.nsid, sector, data, wait))
    }

    fn flush(&mut self) -> Result<(), StorageError> {
        with(|nvme, wait| nvme.flush(self.nsid, wait))
    }
}
