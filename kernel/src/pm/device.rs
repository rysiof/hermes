//! Device power states, and runtime power management with usage counts.
//!
//! ```ignore
//! let uart = hermes::device::get("uart1").unwrap();
//! pm::device::runtime_get(uart)?;   // resumes it, and whatever domains are above it
//! uart.api::<MyUart>().unwrap().send(b"hello");
//! pm::device::runtime_put(uart)?;   // suspends it, and them, unless something else holds them
//! ```
//!
//! Any of these can run a driver's callback in the calling thread, so they can block, and can't be
//! called from an interrupt handler. Only one runs at a time, system-wide. [`state`] is fine anywhere.

use super::{PmError, PowerState};
use crate::device::{Device, device_at};
use crate::irq::in_isr;
use core::sync::atomic::{AtomicU32, Ordering::Relaxed};
use hermes_kcore::device::{DeviceStatus, NO_INDEX};
use hermes_kcore::pm::tree::{self, Node, Tree};
use hermes_kcore::pm::{PmAction, Restore};

/// All devices, by their place in the record section. Other entries there have no parent and
/// nothing below them, so nothing ever reaches them.
pub(super) struct Devices;

impl Tree for Devices {
    fn len(&self) -> usize {
        crate::device::entries().len()
    }

    fn parent(&self, device: usize) -> Option<usize> {
        let parent = device_at(device)?.links().parent;
        (parent != NO_INDEX).then_some(parent as usize)
    }

    fn node(&self, device: usize) -> Node {
        match device_at(device) {
            None => Node::new(),
            Some(d) => Node {
                state: d.power_state(),
                restore: d.restore(),
                usage: d.raw_usage(),
                pending_put: d.pending_put(),
                deadline: d.put_deadline(),
                system_suspended: d.system_suspended(),
            },
        }
    }

    fn set_node(&self, device: usize, node: Node) {
        if let Some(d) = device_at(device) {
            d.set_power_state(node.state);
            d.set_restore(node.restore);
            d.set_raw_usage(node.usage);
            d.set_pending_put(node.pending_put);
            d.set_put_deadline(node.deadline);
            d.set_system_suspended(node.system_suspended);
        }
    }

    fn has_action(&self, device: usize) -> bool {
        device_at(device).is_some_and(|d| d.pm.is_some() && d.is_ready())
    }

    fn act(&self, device: usize, action: PmAction) -> Result<(), i32> {
        // A device that isn't running has nothing to tell, but its state is still kept up to date.
        match device_at(device) {
            Some(d) if d.is_ready() => d.pm.map_or(Ok(()), |pm| pm(d, action)),
            _ => Ok(()),
        }
    }
}

/// How many operations are in progress, whether or not they're blocked. The idle thread leaves
/// devices alone while this isn't zero. Being idle means every thread is blocked, so a plain
/// check at that moment is enough, without having to take a lock it couldn't wait for.
static IN_PROGRESS: AtomicU32 = AtomicU32::new(0);

#[cfg(CONFIG_MULTITHREADING)]
static LOCK: crate::sync::Mutex = crate::sync::Mutex::new();

pub(super) fn in_progress() -> bool {
    IN_PROGRESS.load(Relaxed) != 0
}

/// Runs a whole operation on its own.
pub(super) fn operation<R>(body: impl FnOnce(&Devices) -> Result<R, PmError>) -> Result<R, PmError> {
    if in_isr() {
        return Err(PmError::InInterrupt);
    }
    IN_PROGRESS.fetch_add(1, Relaxed);
    // During boot there's nothing else running, and no thread yet to own a lock.
    #[cfg(CONFIG_MULTITHREADING)]
    let locked = crate::device::threads_running();
    #[cfg(CONFIG_MULTITHREADING)]
    if locked {
        LOCK.lock(crate::time::Timeout::Forever).expect("waiting forever can't fail");
    }
    let result = body(&Devices);
    #[cfg(CONFIG_MULTITHREADING)]
    if locked {
        LOCK.unlock().expect("this thread took it above");
    }
    IN_PROGRESS.fetch_sub(1, Relaxed);
    result
}

pub(super) fn index_of(device: &'static Device) -> Result<usize, PmError> {
    match device.status() {
        DeviceStatus::Ready => Ok(device.links().index as usize),
        _ => Err(PmError::NotReady),
    }
}

/// The device's power state right now.
pub fn state(device: &Device) -> PowerState {
    device.power_state()
}

/// `Active` to `Suspended`. Fails if a usage count is held on it, or something below it is awake.
pub fn suspend(device: &'static Device) -> Result<(), PmError> {
    let index = index_of(device)?;
    operation(|devices| tree::suspend(devices, index))
}

/// `Suspended` to `Active`. Fails if the domain above it isn't active.
pub fn resume(device: &'static Device) -> Result<(), PmError> {
    let index = index_of(device)?;
    operation(|devices| tree::resume(devices, index))
}

/// Takes a hold on a device: resumes it if this is the first, having done the same for the domains
/// above it, turning them on if they were off. It stays active until the matching put.
pub fn runtime_get(device: &'static Device) -> Result<(), PmError> {
    let index = index_of(device)?;
    operation(|devices| tree::get(devices, index))
}

/// Gives up a hold. The last suspends the device, and gives up its hold on the domain above it.
pub fn runtime_put(device: &'static Device) -> Result<(), PmError> {
    let index = index_of(device)?;
    operation(|devices| tree::put(devices, index))
}

#[cfg(CONFIG_WORKQUEUE)]
mod asynchronous {
    use super::*;
    use crate::time::{millis_to_ticks, now, ticks_to_millis};
    use crate::workq::DelayableWork;

    /// One timer is enough for all devices, as each knows when it's due.
    static WORK: DelayableWork = DelayableWork::new(run_due);

    fn schedule_for(next: Option<u64>) {
        if let Some(next) = next {
            WORK.schedule((ticks_to_millis(next.saturating_sub(now())) + 1).max(1));
        }
    }

    fn run_due() {
        let result = operation(|devices| {
            let (next, result) = tree::run_due_puts(devices, now());
            schedule_for(next);
            result
        });
        if let Err(error) = result {
            crate::println!("pm: a delayed put failed: {:?}", error);
        }
    }

    /// As [`runtime_put`], but if this is the last hold it's only given up after `ms` milliseconds,
    /// from the system work queue, unless a get comes along first. For devices used in bursts. Until
    /// then a domain above it can't be turned off. A failure to suspend, being too late to report,
    /// is printed.
    pub fn runtime_put_async(device: &'static Device, ms: u64) -> Result<(), PmError> {
        let index = index_of(device)?;
        operation(|devices| {
            tree::put_async(devices, index, now() + millis_to_ticks(ms))?;
            // Whichever is soonest. Another device may be due before this one.
            let next = (0..devices.len())
                .map(|d| devices.node(d))
                .filter(|n| n.pending_put)
                .map(|n| n.deadline)
                .min();
            schedule_for(next);
            Ok(())
        })
    }
}

#[cfg(CONFIG_WORKQUEUE)]
pub use asynchronous::runtime_put_async;

/// What a device goes back to after its domain is turned on again, if it's waiting for that.
#[doc(hidden)]
pub fn is_waiting_for_power(device: &Device) -> bool {
    device.restore() != Restore::Keep
}
