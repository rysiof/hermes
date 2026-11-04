//! CMUX over a pipe, after Zephyr's `modem_cmux`: a thread reads the line and hands each channel's data to
//! that channel's [`Channel`], which is a pipe of its own. Writing to a channel frames it there and then.
//! The multiplexer itself is `hermes_kcore::modem::cmux`'s.
//!
//! There's one multiplexer, for the one modem a board has, with channels 1 to [`CHANNELS`].

use super::pipe::{Deadline, Pipe};
use crate::lock::{KCell, KernelGuard};
use crate::sync::{Locked, Semaphore};
use crate::thread;
use crate::time::{self, Timeout};
use core::sync::atomic::{AtomicBool, Ordering};
#[cfg(not(target_has_atomic = "ptr"))]
use hermes_arch_api::atomic::*;
use hermes_kcore::buf::ring_buffer::RingBuffer;
pub use hermes_kcore::modem::cmux::DlcState;
use hermes_kcore::modem::cmux::{Cmux, Event};

/// Channels besides the control channel: one for AT commands and one for data, as Zephyr's driver has, and
/// one to spare.
pub const CHANNELS: usize = 3;
const RX_SIZE: usize = 4096;
/// The longest information field taken: 27.010's default N1 with room to spare.
const FRAME: usize = 256;

struct Mux {
    cmux: Cmux<{ CHANNELS + 1 }, FRAME>,
    pipe: Option<&'static dyn Pipe>,
}

static MUX: Locked<Mux> = Locked::new(Mux {
    cmux: Cmux::new(),
    pipe: None,
});
#[allow(clippy::declare_interior_mutable_const)]
const RING: KCell<RingBuffer<RX_SIZE>> = KCell::new(RingBuffer::new());
static RX: [KCell<RingBuffer<RX_SIZE>>; CHANNELS] = [RING; CHANNELS];
#[allow(clippy::declare_interior_mutable_const)]
const SEMAPHORE: Semaphore = Semaphore::new(0, 1);
static READABLE: [Semaphore; CHANNELS] = [SEMAPHORE; CHANNELS];
/// Given whenever a channel opens or closes.
static CHANGED: Semaphore = Semaphore::new(0, 1);
static STARTED: AtomicBool = AtomicBool::new(false);

fn lock() -> crate::sync::LockedGuard<Mux> {
    match MUX.lock(Timeout::Forever) {
        Ok(guard) => guard,
        Err(error) => panic!("the multiplexer's lock: {error:?}"),
    }
}

fn mux_thread() {
    let mut buffer = [0; 128];
    loop {
        let (pipe, wait) = {
            let guard = lock();
            let wait = guard.cmux.deadline().map_or(Timeout::from_millis(200), |at| {
                Timeout::from_millis(at.saturating_sub(time::uptime_millis()).max(1))
            });
            (guard.pipe, wait)
        };
        let Some(pipe) = pipe else {
            thread::sleep(10);
            continue;
        };
        let count = super::pipe::read(pipe, &mut buffer, wait);
        let mut guard = lock();
        if guard.pipe.is_none() {
            // Disconnected while reading: what was read was the caller's, and it's lost, as AT is retried.
            continue;
        }
        let now = time::uptime_millis();
        let mux = &mut *guard;
        let mut out = |bytes: &[u8]| {
            pipe.write(bytes);
        };
        mux.cmux.input(&buffer[..count], &mut out, &mut |event| match event {
            Event::Data { dlci, data } => {
                let index = usize::from(dlci) - 1;
                {
                    let mut kernel = KernelGuard::lock();
                    RX[index].get(&mut kernel.token).put(data);
                }
                READABLE[index].give();
            }
            Event::Opened(_) | Event::Closed(_) => {
                CHANGED.give();
                // Whoever's reading a channel that closed should look again.
                READABLE.iter().for_each(|s| s.give());
            }
            Event::Status { .. } => {}
        });
        mux.cmux.poll(now, &mut out);
    }
}

thread!(
    CMUX_THREAD,
    stack = hermes_config::MODEM_CMUX_STACK_SIZE as usize,
    priority = 4,
    mux_thread
);

/// Why the multiplexer or a channel didn't open.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CmuxError {
    /// The modem said DM, or never answered SABM.
    Refused,
    TimedOut,
    /// Not a channel there is.
    BadChannel,
}

fn wait_for(dlci: u8, timeout: Timeout) -> Result<(), CmuxError> {
    let deadline = Deadline::new(timeout);
    loop {
        match lock().cmux.state(dlci) {
            DlcState::Open => return Ok(()),
            DlcState::Refused => return Err(CmuxError::Refused),
            _ => {}
        }
        if deadline.passed() {
            return Err(CmuxError::TimedOut);
        }
        let _ = CHANGED.take(Timeout::from_millis(50));
    }
}

/// Starts multiplexing on `pipe`, which the modem has just been told to with `AT+CMUX=0`, and opens the
/// control channel.
pub fn connect(pipe: &'static dyn Pipe, timeout: Timeout) -> Result<(), CmuxError> {
    {
        let mut guard = lock();
        guard.pipe = Some(pipe);
        // A new multiplexer, but the same count of what's been found wrong on the line.
        let stats = guard.cmux.decoder.stats;
        guard.cmux = Cmux::new();
        guard.cmux.decoder.stats = stats;
        guard.cmux.open(0, time::uptime_millis(), &mut |bytes| {
            pipe.write(bytes);
        });
    }
    if !STARTED.swap(true, Ordering::AcqRel) {
        CMUX_THREAD.start();
    }
    wait_for(0, timeout)
}

/// One channel, as a pipe.
pub struct Channel {
    dlci: u8,
}

const fn channel(dlci: u8) -> Channel {
    Channel { dlci }
}

static CHANNEL_PIPES: [Channel; CHANNELS] = [channel(1), channel(2), channel(3)];

/// Opens channel `dlci`, from 1 to [`CHANNELS`].
pub fn open(dlci: u8, timeout: Timeout) -> Result<&'static Channel, CmuxError> {
    let pipe = CHANNEL_PIPES
        .get(usize::from(dlci).wrapping_sub(1))
        .ok_or(CmuxError::BadChannel)?;
    {
        let mut guard = lock();
        let Some(line) = guard.pipe else {
            return Err(CmuxError::Refused);
        };
        guard.cmux.open(dlci, time::uptime_millis(), &mut |bytes| {
            line.write(bytes);
        });
    }
    wait_for(dlci, timeout)?;
    Ok(pipe)
}

/// Closes the multiplexer, its channels with it, as the modem goes back to AT commands on the line.
pub fn disconnect(timeout: Timeout) -> Result<(), CmuxError> {
    {
        let mut guard = lock();
        let Some(line) = guard.pipe else { return Ok(()) };
        guard.cmux.close(0, time::uptime_millis(), &mut |bytes| {
            line.write(bytes);
        });
    }
    let deadline = Deadline::new(timeout);
    let result = loop {
        if !matches!(lock().cmux.state(0), DlcState::Closing { .. }) {
            break Ok(());
        }
        if deadline.passed() {
            break Err(CmuxError::TimedOut);
        }
        let _ = CHANGED.take(Timeout::from_millis(50));
    };
    // The line's the caller's again, for AT commands: this thread stops reading it.
    lock().pipe = None;
    result
}

/// Frames that failed their FCS, and frames that were good, so far.
pub fn fcs_stats() -> (u32, u32) {
    let guard = lock();
    (guard.cmux.decoder.stats.bad_fcs, guard.cmux.decoder.stats.good)
}

impl Pipe for Channel {
    fn write(&self, data: &[u8]) -> usize {
        let mut guard = lock();
        let Some(line) = guard.pipe else { return 0 };
        guard.cmux.write(self.dlci, data, &mut |bytes| {
            line.write(bytes);
        })
    }

    fn read(&self, buffer: &mut [u8]) -> usize {
        let mut guard = KernelGuard::lock();
        RX[usize::from(self.dlci) - 1].get(&mut guard.token).get(buffer)
    }

    fn readable(&self) -> &'static Semaphore {
        &READABLE[usize::from(self.dlci) - 1]
    }

    fn is_open(&self) -> bool {
        lock().cmux.is_open(self.dlci)
    }
}
