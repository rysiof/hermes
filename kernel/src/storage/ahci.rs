//! Serial ATA disks on the board's AHCI controller, which Zephyr has no driver for: the controller's started
//! the first time it's asked for, and each port's disk of 512-byte sectors is a [`BlockDevice`].
//!
//! A command waits for its end by sleeping on the controller's interrupt for a tick at most between looks,
//! or with no interrupt by letting anything else run, for `AHCI_REQUEST_TIMEOUT` seconds, each command its
//! own. One given up on has its port stopped and its disk reset before the buffer it had is anyone else's,
//! and if the port won't stop nothing more is sent: see `hermes_kcore::storage::ahci`. Stopping the port, the
//! disk's link coming back and the disk being ready each have as long again.
//!
//! ```ignore
//! hermes::fs::mount("sata", hermes::storage::ahci::disk(0)?)?;
//! ```

use crate::sync::{Locked, Semaphore};
use crate::thread;
use crate::time::{self, Timeout};
use core::sync::atomic::{AtomicU32, Ordering};
pub use hermes_drivers::storage::ahci::Mode;
use hermes_drivers::storage::ahci::{self as hw, Controller};
use hermes_kcore::irq::IrqClaim;
use hermes_kcore::storage::ahci::Pause;
use hermes_kcore::storage::nvme::{Deadline, Wait};
use hermes_kcore::storage::{BlockDevice, StorageError};

pub use hermes_kcore::storage::ahci::{Drive, Kind};

const TIMEOUT_MS: u64 = hermes_config::AHCI_REQUEST_TIMEOUT as u64 * 1000;

static EVENTS: Semaphore = Semaphore::new(0, 1_000_000);
static INTERRUPTS: AtomicU32 = AtomicU32::new(0);
/// Waits that ended because the interrupt woke them, not by their tick running out.
static WAKES: AtomicU32 = AtomicU32::new(0);

struct Open {
    ahci: Controller,
    mode: Mode,
    connected: bool,
}

/// The controller once it's been asked for, or why there isn't one.
struct State {
    tried: bool,
    open: Result<Open, StorageError>,
}

static STATE: Locked<State> = Locked::new(State {
    tried: false,
    open: Err(StorageError::NoDevice),
});

/// A message is this controller's and nobody else's, and there's nothing to quiet: what it has to say is
/// whoever's waiting's to read and clear.
fn on_interrupt(_arg: usize) -> IrqClaim {
    INTERRUPTS.fetch_add(1, Ordering::Relaxed);
    EVENTS.give();
    IrqClaim::Handled
}

/// Says whether to go on waiting, each command for `AHCI_REQUEST_TIMEOUT` from its start: between looks it
/// sleeps until the controller's interrupt, or for a tick, or with no interrupt lets anything else run.
struct Waiter {
    connected: bool,
    deadline: Deadline,
}

fn waiter(connected: bool) -> Waiter {
    Waiter {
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
            if EVENTS.take(Timeout::from_millis(1)).is_ok() {
                WAKES.fetch_add(1, Ordering::Relaxed);
            }
        } else {
            thread::yield_now();
        }
        true
    }
}

impl Pause for Waiter {
    fn pause_ms(&mut self, ms: u32) {
        // Not `sleep`, which counts from the start of this tick and so can be short.
        time::sleep_us(u64::from(ms) * 1000);
    }
}

fn open() -> Result<Open, StorageError> {
    let found = hw::open()?;
    let connected = found.mode == Mode::Msi
        && crate::irq::connect_shared(found.interrupt.0, found.interrupt.1, on_interrupt, 0).is_ok();
    let mut open = Open {
        ahci: found.controller,
        mode: found.mode,
        connected,
    };
    open.ahci.start(connected, &mut waiter(connected))?;
    Ok(open)
}

/// Starts the controller out of line, as what it builds is big.
#[inline(never)]
fn start(state: &mut State) {
    state.tried = true;
    state.open = open();
}

fn with<R>(f: impl FnOnce(&mut Controller, &mut dyn Pause) -> Result<R, StorageError>) -> Result<R, StorageError> {
    let mut state = STATE.lock(Timeout::Forever).map_err(|_| StorageError::Busy)?;
    if !state.tried {
        start(&mut state);
    }
    match &mut state.open {
        Ok(open) => {
            let mut wait = waiter(open.connected);
            f(&mut open.ahci, &mut wait)
        }
        Err(error) => Err(*error),
    }
}

/// The controller's AHCI version, as its VS register has it: 0x0001_0000 for 1.0.
pub fn version() -> Result<u32, StorageError> {
    with(|ahci, _| Ok(ahci.version()))
}

/// What's on each port that has anything, in port order.
pub fn drives() -> Result<super::Vec<Drive>, StorageError> {
    with(|ahci, _| Ok(ahci.drives().collect()))
}

/// How its interrupt's getting on.
#[derive(Clone, Copy, Debug)]
pub struct Interrupts {
    pub connected: bool,
    pub mode: Option<Mode>,
    /// How many its handler has taken.
    pub count: u32,
    /// How many waits it ended, rather than their tick running out.
    pub wakes: u32,
}

pub fn interrupts() -> Interrupts {
    let (connected, mode) = match STATE.lock(Timeout::Forever).as_deref() {
        Ok(State { open: Ok(open), .. }) => (open.connected, Some(open.mode)),
        _ => (false, None),
    };
    Interrupts {
        connected,
        mode,
        count: INTERRUPTS.load(Ordering::Relaxed),
        wakes: WAKES.load(Ordering::Relaxed),
    }
}

/// Ports stopped after a command of theirs failed or was given up on.
pub fn recoveries() -> Result<u32, StorageError> {
    with(|ahci, _| Ok(ahci.recoveries()))
}

/// The disk on a port, if it's one of 512-byte sectors.
pub fn disk(port: u8) -> Result<AhciDisk, StorageError> {
    let drive = with(|ahci, _| ahci.drive(port).ok_or(StorageError::NoDevice))?;
    if drive.kind != Kind::Disk
        || drive.sector_size as usize != hermes_kcore::storage::SECTOR_SIZE
        || drive.sectors == 0
    {
        return Err(StorageError::Unsupported);
    }
    Ok(AhciDisk {
        port,
        sectors: drive.sectors,
    })
}

/// A port's disk. Any number can be open, and they take turns at the controller.
pub struct AhciDisk {
    port: u8,
    sectors: u64,
}

impl AhciDisk {
    pub fn port(&self) -> u8 {
        self.port
    }
}

impl BlockDevice for AhciDisk {
    fn sector_count(&self) -> u64 {
        self.sectors
    }

    fn read(&mut self, sector: u64, buffer: &mut [u8]) -> Result<(), StorageError> {
        with(|ahci, wait| ahci.read(self.port, sector, buffer, wait))
    }

    fn write(&mut self, sector: u64, data: &[u8]) -> Result<(), StorageError> {
        with(|ahci, wait| ahci.write(self.port, sector, data, wait))
    }

    fn flush(&mut self) -> Result<(), StorageError> {
        with(|ahci, wait| ahci.flush(self.port, wait))
    }
}
