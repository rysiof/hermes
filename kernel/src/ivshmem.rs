//! QEMU's ivshmem, as Zephyr's `ivshmem` API has it: the shared memory, this machine's ID, ringing a peer, and
//! being rung, with a `PollSignal` raised for each ring of a vector. The device is
//! `hermes_drivers::virtualization::ivshmem`'s; what's here routes its vectors at boot, to interrupts on x86 and
//! elsewhere to a thread that looks at their words in memory every millisecond. See docs/DESIGN.md §7.65.
//!
//! ```ignore
//! let ivshmem = hermes::ivshmem::get("ivshmem0").unwrap();
//! let (address, size) = ivshmem.mem();
//! ivshmem.int_peer(peer, 0)?;
//! ```
//!
//! Not `hermes::ipc`, which is Hermes's own rendezvous between domains in one image.

#[cfg(CONFIG_POLL)]
use crate::poll::PollSignal;
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use hermes_drivers::bus::SetOnce;
pub use hermes_drivers::virtualization::ivshmem::{Ivshmem, POLLED, VECTORS};
use hermes_kcore::irq::IrqClaim;
pub use hermes_kcore::ivshmem::IvshmemError;

/// Doorbells, as many as a machine has here.
const DEVICES: usize = 2;
static ROUTED: [SetOnce<Ivshmem>; DEVICES] = [const { SetOnce::new() }; DEVICES];
static COUNT: AtomicUsize = AtomicUsize::new(0);
static POLLING: AtomicBool = AtomicBool::new(false);

/// The ivshmem with this devicetree label or path, if it's started.
pub fn get(name: &str) -> Option<&'static Ivshmem> {
    let device = crate::device::get(name)?;
    device.is_ready().then(|| device.api::<&'static Ivshmem>().copied())?
}

#[cfg(CONFIG_POLL)]
/// Each ring of `vector` raises `signal`, with the vector, as Zephyr's `ivshmem_register_handler`. A vector has
/// one handler, so this takes the place of an IPM's or a mailbox's on it.
pub fn register_handler(
    ivshmem: &'static Ivshmem,
    signal: &'static PollSignal,
    vector: u16,
) -> Result<(), IvshmemError> {
    let index = usize::from(vector);
    if index >= VECTORS {
        return Err(IvshmemError::NoSuchVector);
    }
    SIGNALS[index].set(signal);
    ivshmem.set_handler(vector, Some((raise, index)))
}

#[cfg(CONFIG_POLL)]
static SIGNALS: [SetOnce<PollSignal>; VECTORS] = [const { SetOnce::new() }; VECTORS];

#[cfg(CONFIG_POLL)]
fn raise(index: usize, vector: u16) {
    if let Some(signal) = SIGNALS[index].get() {
        signal.raise(i32::from(vector));
    }
}

/// For a vector's interrupt: `arg` is the device's index, times 256, and the vector.
fn on_interrupt(arg: usize) -> IrqClaim {
    match ROUTED[(arg >> 8) % DEVICES].get() {
        Some(ivshmem) => {
            ivshmem.on_vector((arg & 0xff) as u16);
            IrqClaim::Handled
        }
        None => IrqClaim::NotMine,
    }
}

fn poll_all() {
    loop {
        for slot in ROUTED.iter().take(COUNT.load(Ordering::Acquire)) {
            if let Some(ivshmem) = slot.get() {
                ivshmem.poll();
            }
        }
        crate::time::sleep(1);
    }
}

crate::thread!(POLLER, stack = 2048, priority = 4, poll_all);

/// Routes a started doorbell's vectors: their interrupts, or the thread that looks for them.
pub(crate) fn route(ivshmem: &'static Ivshmem, priority: u8) -> Result<(), i32> {
    if !ivshmem.is_started() || ivshmem.vectors() == 0 {
        return Ok(());
    }
    let index = COUNT.load(Ordering::Acquire);
    if index >= DEVICES {
        return Err(-12);
    }
    ROUTED[index].set(ivshmem);
    COUNT.store(index + 1, Ordering::Release);
    if POLLED {
        if !POLLING.swap(true, Ordering::AcqRel) {
            POLLER.start();
        }
    } else {
        for vector in 0..ivshmem.vectors() {
            let line = ivshmem.line() + u32::from(vector);
            crate::irq::connect_shared(line, priority, on_interrupt, index << 8 | usize::from(vector))
                .map_err(|_| -16)?;
        }
    }
    ivshmem.unmask();
    Ok(())
}

macro_rules! route_node {
    ($node:ident) => {
        const _: () = {
            fn start() -> Result<(), i32> {
                use hermes_dt::nodes::$node as node;
                route(
                    &hermes_drivers::virtualization::ivshmem::$node::IVSHMEM,
                    node::IRQ_PRIORITY,
                )
            }
            hermes_kcore::sys_init!(start, Application, 0);
        };
    };
}

hermes_dt::dt_foreach_okay_qemu_ivshmem!(route_node);

#[cfg(CONFIG_IVSHMEM_SHELL)]
mod shell {
    //! `ivshmem`, `IVSHMEM_SHELL`: what Zephyr's shows, the memory, this machine's ID and its vectors.

    use crate::shell::Shell;
    use core::fmt::Write;

    fn show(shell: &mut Shell, _args: &[&str]) -> Result<(), i32> {
        let Some(ivshmem) = super::ROUTED[0].get().or_else(|| super::first()) else {
            let _ = writeln!(shell, "ivshmem: none started");
            return Err(-19);
        };
        let (address, size) = ivshmem.mem();
        let _ = writeln!(shell, "IVshmem up and running:");
        let _ = writeln!(shell, "  Shared memory: {address:#x} of size {size} bytes");
        let _ = writeln!(shell, "  Peer id: {}", ivshmem.id());
        let _ = writeln!(shell, "  Notification vectors: {}", ivshmem.vectors());
        let _ = writeln!(shell, "  Rings: {}", ivshmem.rings());
        Ok(())
    }

    crate::shell_cmd!(
        "ivshmem",
        help = "The shared memory, this machine's ID and its vectors",
        handler = show
    );
}

/// The first ivshmem, started, whether or not it's a doorbell.
#[cfg(CONFIG_IVSHMEM_SHELL)]
fn first() -> Option<&'static Ivshmem> {
    let mut found = None;
    macro_rules! look {
        ($node:ident) => {
            if found.is_none() && hermes_drivers::virtualization::ivshmem::$node::IVSHMEM.is_started() {
                found = Some(&hermes_drivers::virtualization::ivshmem::$node::IVSHMEM);
            }
        };
    }
    hermes_dt::dt_foreach_okay_qemu_ivshmem!(look);
    found
}
