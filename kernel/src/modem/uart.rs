//! The board's modem UART as a [`Pipe`], after Zephyr's `modem_backend_uart`: the devicetree's
//! `chosen { hermes,modem-uart }`, on QEMU the second `-serial`. Its receive interrupt moves what's arrived
//! into a ring of `CONFIG_MODEM_BACKEND_UART_RX_SIZE` bytes, and gives the pipe's semaphore; sending waits
//! for the transmitter, a byte at a time, which QEMU never keeps waiting.
//!
//! A ring that's full loses what comes after, counted by [`overruns`]: nothing above here is meant to read so
//! slowly, and PPP's FCS and CMUX's then see to it that nothing lost is taken for something else.

use super::pipe::Pipe;
use crate::lock::{KCell, KernelGuard};
use crate::sync::Semaphore;
use crate::uart::IrqUart;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};
#[cfg(not(target_has_atomic = "ptr"))]
use hermes_arch_api::atomic::*;
use hermes_drivers::serial::Uart;
use hermes_kcore::buf::ring_buffer::RingBuffer;

macro_rules! modem_uart {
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
hermes_dt::dt_chosen_modem_uart!(modem_uart);

const RX_SIZE: usize = hermes_config::MODEM_BACKEND_UART_RX_SIZE as usize;

static DEVICE: Device = Device::new(hermes_dt::chosen::modem_uart::REG_ADDR);
crate::uart_port!(
    PORT,
    Device,
    &DEVICE,
    (
        hermes_dt::chosen::modem_uart::IRQ,
        hermes_dt::chosen::modem_uart::IRQ_PRIORITY
    ),
    TX_LINE
);

static RX: KCell<RingBuffer<RX_SIZE>> = KCell::new(RingBuffer::new());
static READABLE: Semaphore = Semaphore::new(0, 1);
static OVERRUNS: AtomicU32 = AtomicU32::new(0);
static OPENED: AtomicBool = AtomicBool::new(false);

fn on_interrupt(uart: &IrqUart<Device>) {
    let mut chunk = [0; 32];
    let mut any = false;
    loop {
        let (count, _stop) = uart.fifo_read(&mut chunk);
        if count == 0 {
            break;
        }
        any = true;
        let mut guard = KernelGuard::lock();
        let put = RX.get(&mut guard.token).put(&chunk[..count]);
        if put < count {
            OVERRUNS.fetch_add((count - put) as u32, Ordering::Relaxed);
        }
    }
    if any {
        READABLE.give();
    }
}

/// The modem's UART.
pub struct UartPipe;

/// Bytes lost to a full ring, so far.
pub fn overruns() -> u32 {
    OVERRUNS.load(Ordering::Relaxed)
}

/// Why the UART can't be had.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum OpenError {
    /// Its interrupt line, or the port, is someone else's.
    Busy,
}

/// The modem's UART as a pipe, with its receive interrupt on. Only the first call sets it up.
pub fn open() -> Result<&'static UartPipe, OpenError> {
    static PIPE: UartPipe = UartPipe;
    if OPENED.swap(true, Ordering::AcqRel) {
        return Ok(&PIPE);
    }
    DEVICE.init();
    let uart = PORT.irq_driven(on_interrupt).map_err(|_| OpenError::Busy)?;
    uart.rx_irq(true);
    // A CMSDK UART only interrupts for what comes after, so look for anything already there.
    on_interrupt(&uart);
    Ok(&PIPE)
}

impl Pipe for UartPipe {
    fn write(&self, data: &[u8]) -> usize {
        for byte in data {
            DEVICE.putc(*byte);
        }
        data.len()
    }

    fn read(&self, buffer: &mut [u8]) -> usize {
        let mut guard = KernelGuard::lock();
        RX.get(&mut guard.token).get(buffer)
    }

    fn readable(&self) -> &'static Semaphore {
        &READABLE
    }
}
