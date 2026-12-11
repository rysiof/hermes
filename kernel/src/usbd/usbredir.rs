//! `UDC_USBREDIR`: a device controller whose bus is usbredir's protocol, on the UART chosen in the
//! devicetree as `hermes,usbredir-uart`, which on QEMU is a `-serial` whose chardev is the socket QEMU's
//! `usb-redir` in another machine reads. That machine's host controller then has this device on one of its
//! ports. The protocol's half is `hermes_kcore::usbd::usbredir`'s; here are the UART and the thread.
//!
//! The UART's receive interrupt moves what's come into a ring of `UDC_USBREDIR_RX_SIZE` bytes and wakes the
//! thread, as a class's user does when it has something new; the thread gives the bridge what's come, as
//! much as it takes, and lets it go on with what's waiting. What the bridge says goes out a byte at a time,
//! which QEMU never keeps waiting.

use super::{UsbdError, kick, lock, moved, wait_for_kick};
use crate::lock::{KCell, KernelGuard};
use crate::uart::IrqUart;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};
#[cfg(not(target_has_atomic = "ptr"))]
use hermes_arch_api::atomic::*;
use hermes_drivers::serial::{Uart, UartIrq};
use hermes_kcore::buf::ring_buffer::RingBuffer;
pub use hermes_kcore::usbd::usbredir::Counts;
use hermes_kcore::usbd::usbredir::{Sink, fill_ring};

macro_rules! usbredir_uart {
    (hermes_ns16550_pio, $node:ident) => {
        type Device = hermes_drivers::serial::ns16550_pio::Ns16550Pio;
        const TX_LINE: Option<(u32, u8)> = None;
    };
    (ns16550, $node:ident) => {
        type Device = hermes_drivers::serial::ns16550::Ns16550;
        const TX_LINE: Option<(u32, u8)> = None;
    };
    (arm_pl011, $node:ident) => {
        type Device = hermes_drivers::serial::pl011::Pl011;
        const TX_LINE: Option<(u32, u8)> = None;
    };
    (arm_cmsdk_uart, $node:ident) => {
        type Device = hermes_drivers::serial::cmsdk::Cmsdk;
        const TX_LINE: Option<(u32, u8)> = Some((
            hermes_dt::nodes::$node::IRQ_1,
            hermes_dt::nodes::$node::IRQ_PRIORITY_1,
        ));
    };
}
hermes_dt::dt_chosen_usbredir_uart!(usbredir_uart);

const RX_SIZE: usize = hermes_config::UDC_USBREDIR_RX_SIZE as usize;
/// The largest transfer either way, and its header.
const BUFFER: usize = hermes_config::UDC_USBREDIR_BUFFER_SIZE as usize;

/// How many IN transfers can wait.
const PENDING: usize = hermes_config::UDC_USBREDIR_PENDING as usize;

pub(crate) type Bridge = hermes_kcore::usbd::usbredir::Bridge<BUFFER, PENDING>;

static DEVICE: Device = Device::new(hermes_dt::chosen::usbredir_uart::REG_ADDR);
crate::uart_port!(
    PORT,
    Device,
    &DEVICE,
    (
        hermes_dt::chosen::usbredir_uart::IRQ,
        hermes_dt::chosen::usbredir_uart::IRQ_PRIORITY
    ),
    TX_LINE
);

static RX: KCell<RingBuffer<RX_SIZE>> = KCell::new(RingBuffer::new());
static OVERRUNS: AtomicU32 = AtomicU32::new(0);
static STARTED: AtomicBool = AtomicBool::new(false);
/// The ring was full, and the receive interrupt's off.
static PAUSED: AtomicBool = AtomicBool::new(false);

/// The receive interrupt's handler, and what [`start`] calls once itself: the kernel lock's held from the
/// first read to the last put, so that the interrupt can't come between a byte read here and its put, and
/// put the bytes after it first.
fn on_interrupt(_uart: &IrqUart<Device>) {
    drain();
}

/// Moves what the UART has into the ring, as much as there's room for. With the ring full, what's left stays
/// in the UART's FIFO and the receive interrupt's turned off until the thread has made room, so that QEMU
/// stops taking bytes from the socket rather than this losing them: a guest such as Linux sends a network
/// device's frames faster than the thread takes them, and a byte lost is the protocol lost.
fn drain() {
    let mut guard = KernelGuard::lock();
    let filled = fill_ring(RX.get(&mut guard.token), |chunk| DEVICE.fifo_read(chunk).0);
    if filled.full {
        DEVICE.rx_irq(false);
        PAUSED.store(true, Ordering::Release);
    }
    if filled.lost > 0 {
        OVERRUNS.fetch_add(filled.lost as u32, Ordering::Relaxed);
    }
    drop(guard);
    if filled.moved > 0 {
        kick();
    }
}

/// Once the thread's made room in a ring that was full, the UART's let go on.
fn resume() {
    if PAUSED.swap(false, Ordering::AcqRel) {
        DEVICE.rx_irq(true);
        // What waited in the FIFO, which a CMSDK UART won't interrupt for.
        drain();
    }
}

/// Bytes lost to a full ring: none, as a full ring holds the UART back.
pub fn overruns() -> u32 {
    OVERRUNS.load(Ordering::Relaxed)
}

/// What the bridge has done so far.
pub fn counts() -> Counts {
    lock().bridge.counts()
}

/// Whether the guest is being held back: an OUT the device has no room for, or more INs than can wait.
pub fn is_holding() -> bool {
    lock().bridge.is_holding()
}

/// Whether the guest has been told the device is there.
pub fn is_connected() -> bool {
    lock().bridge.is_connected()
}

struct Line;

impl Sink for Line {
    fn send(&mut self, bytes: &[u8]) {
        for byte in bytes {
            DEVICE.putc(*byte);
        }
    }
}

/// What's moved but for the interrupt endpoints' packets.
fn progress(bridge: &Bridge) -> Counts {
    Counts {
        interrupt_in: 0,
        ..bridge.counts()
    }
}

/// One go at everything: what's come is given to the bridge until it takes no more, and what's waiting is
/// gone on with. Says whether anything happened.
fn step() -> bool {
    let mut stack = lock();
    let super::Stack {
        device,
        functions,
        bridge,
    } = &mut *stack;
    let Some(device) = device.as_mut() else {
        return false;
    };
    let mut any = false;
    functions.classes(|classes| {
        loop {
            let mut chunk = [0u8; 256];
            let length = {
                let mut guard = KernelGuard::lock();
                RX.get(&mut guard.token).peek(&mut chunk)
            };
            let used = if length > 0 {
                bridge.receive(device, classes, &chunk[..length], &mut Line)
            } else {
                0
            };
            {
                let mut guard = KernelGuard::lock();
                RX.get(&mut guard.token).skip(used);
            }
            if used > 0 {
                resume();
            }
            let (before, held) = (progress(bridge), bridge.is_holding());
            bridge.poll(device, classes, &mut Line);
            // An interrupt endpoint's packets aren't progress to go round again for: one that always has
            // something would keep this thread here, and they're sent at the next look anyway.
            let progressed = used > 0 || progress(bridge) != before || bridge.is_holding() != held;
            any |= progressed;
            if !progressed {
                break;
            }
        }
    });
    any
}

/// Whether NCM has frames gathering in a block and the host's waiting for one, for the thread to send it within
/// GATHER_MS. A host that isn't asking gets nothing sooner, so the thread doesn't wake each millisecond for it.
#[cfg(CONFIG_USBD_CDC_NCM_CLASS)]
fn gathering_for_the_host() -> bool {
    let stack = lock();
    stack.functions.ncm.unsent() > 0 && stack.bridge.ins_waiting()
}

fn run() {
    loop {
        if step() {
            moved();
        }
        // DFU_DETACH's wait for a reset runs out by the clock.
        #[cfg(CONFIG_USBD_DFU)]
        lock().functions.dfu.tick(crate::time::uptime_millis());
        #[cfg(CONFIG_USBD_CDC_NCM_CLASS)]
        if gathering_for_the_host() {
            wait_for_kick(super::cdc_ncm::GATHER_MS);
            continue;
        }
        wait_for_kick(10);
    }
}

// As the system work queue's, above the application's main thread.
crate::thread!(
    THREAD,
    stack = hermes_config::USBD_THREAD_STACK_SIZE as usize,
    priority = 8,
    run
);

/// Opens the UART, says hello, and starts the thread.
pub(crate) fn start() -> Result<(), UsbdError> {
    if STARTED.swap(true, Ordering::AcqRel) {
        return Err(UsbdError::AlreadyEnabled);
    }
    DEVICE.init();
    let uart = PORT.irq_driven(on_interrupt).map_err(|_| UsbdError::Controller)?;
    lock().bridge.start(&mut Line);
    uart.rx_irq(true);
    // A CMSDK UART only interrupts for what comes after, so look for anything already there.
    on_interrupt(&uart);
    THREAD.start();
    Ok(())
}
