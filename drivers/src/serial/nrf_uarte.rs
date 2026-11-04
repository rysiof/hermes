//! Nordic's UARTE, the UART with EasyDMA of the nRF52 and later: Zephyr's `uart_nrfx_uarte`. Its bytes go
//! to and from memory by DMA, never through a register, and EasyDMA only reaches RAM, so each direction has a
//! byte of RAM here that's the buffer, one byte long. Each thing it can do is a task register to write a 1 to,
//! and each thing that's happened is an event register to write a 0 to, as on the nRF51's UART.
//!
//! The receiver is started into its byte, and ENDRX says it's there. Starting it again for the next is what
//! taking it does: bytes that come in between wait in the UARTE's own FIFO.

use super::Uart;
use core::sync::atomic::{AtomicU8, Ordering::SeqCst};
use hermes_dt::chosen::console as node;

const TASKS_STARTRX: usize = 0x000;
const TASKS_STARTTX: usize = 0x008;
const EVENTS_ENDRX: usize = 0x110;
const EVENTS_ENDTX: usize = 0x120;
const EVENTS_ERROR: usize = 0x124;
const INTENSET: usize = 0x304;
const INTENCLR: usize = 0x308;
const ERRORSRC: usize = 0x480;
const ENABLE: usize = 0x500;
const PSEL_RTS: usize = 0x508;
const PSEL_TXD: usize = 0x50c;
const PSEL_CTS: usize = 0x510;
const PSEL_RXD: usize = 0x514;
const BAUDRATE: usize = 0x524;
const RXD_PTR: usize = 0x534;
const RXD_MAXCNT: usize = 0x538;
const RXD_AMOUNT: usize = 0x53c;
const TXD_PTR: usize = 0x544;
const TXD_MAXCNT: usize = 0x548;
const CONFIG: usize = 0x56c;

const ENABLE_UARTE: u32 = 8;
const PSEL_DISCONNECTED: u32 = 1 << 31;
const INT_ENDRX: u32 = 1 << 4;
const ERRORSRC_ALL: u32 = 0xf;

/// BAUDRATE's value for a rate, from the product specification's table: it isn't the rate times anything
/// exact, so there's no working it out.
pub const fn baudrate(speed: u32) -> Option<u32> {
    Some(match speed {
        1200 => 0x0004_f000,
        2400 => 0x0009_d000,
        4800 => 0x0013_b000,
        9600 => 0x0027_5000,
        14400 => 0x003a_f000,
        19200 => 0x004e_a000,
        28800 => 0x0075_c000,
        38400 => 0x009d_0000,
        57600 => 0x00eb_0000,
        76800 => 0x013a_9000,
        115200 => 0x01d6_0000,
        230400 => 0x03b0_0000,
        250000 => 0x0400_0000,
        460800 => 0x0740_0000,
        921600 => 0x0f00_0000,
        1000000 => 0x1000_0000,
        _ => return None,
    })
}

const BAUDRATE_VALUE: u32 = match baudrate(node::CURRENT_SPEED) {
    Some(value) => value,
    None => panic!("the UARTE has no BAUDRATE for the console's current-speed"),
};

/// What EasyDMA reads a byte to send from, and writes one that's come to.
static TX_BYTE: AtomicU8 = AtomicU8::new(0);
static RX_BYTE: AtomicU8 = AtomicU8::new(0);

pub struct NrfUarte {
    base: usize,
}

impl NrfUarte {
    pub const fn new(base: usize) -> Self {
        Self { base }
    }

    fn read(&self, offset: usize) -> u32 {
        // SAFETY: this device's register block, from the devicetree.
        unsafe { ((self.base + offset) as *const u32).read_volatile() }
    }

    fn write(&self, offset: usize, value: u32) {
        // SAFETY: as above.
        unsafe { ((self.base + offset) as *mut u32).write_volatile(value) };
    }

    fn start_rx(&self) {
        self.write(RXD_PTR, RX_BYTE.as_ptr() as u32);
        self.write(RXD_MAXCNT, 1);
        self.write(TASKS_STARTRX, 1);
    }
}

impl Uart for NrfUarte {
    fn init(&self) {
        self.write(ENABLE, 0);
        self.write(PSEL_TXD, node::TX_PIN);
        self.write(PSEL_RXD, node::RX_PIN);
        self.write(PSEL_RTS, PSEL_DISCONNECTED);
        self.write(PSEL_CTS, PSEL_DISCONNECTED);
        self.write(BAUDRATE, BAUDRATE_VALUE);
        // 8 data bits, no parity, one stop bit, no flow control.
        self.write(CONFIG, 0);
        self.write(ENABLE, ENABLE_UARTE);
        self.write(EVENTS_ENDRX, 0);
        self.write(EVENTS_ERROR, 0);
        self.start_rx();
    }

    fn putc(&self, byte: u8) {
        TX_BYTE.store(byte, SeqCst);
        self.write(EVENTS_ENDTX, 0);
        self.write(TXD_PTR, TX_BYTE.as_ptr() as u32);
        self.write(TXD_MAXCNT, 1);
        self.write(TASKS_STARTTX, 1);
        // ENDTX says the last byte of the buffer has gone, so the buffer can be written again.
        while self.read(EVENTS_ENDTX) == 0 {}
    }

    /// A byte that came with a framing, parity or break error is thrown away, and so is the overrun's: the
    /// errors are cleared, by writing back what ERRORSRC says, and the receiver started again.
    fn poll_in(&self) -> Option<u8> {
        loop {
            if self.read(EVENTS_ENDRX) == 0 {
                return None;
            }
            self.write(EVENTS_ENDRX, 0);
            let received = self.read(RXD_AMOUNT);
            let byte = RX_BYTE.load(SeqCst);
            let errors = if self.read(EVENTS_ERROR) != 0 {
                self.write(EVENTS_ERROR, 0);
                let source = self.read(ERRORSRC) & ERRORSRC_ALL;
                self.write(ERRORSRC, source);
                source
            } else {
                0
            };
            self.start_rx();
            if received == 1 && errors == 0 {
                return Some(byte);
            }
        }
    }

    fn rx_interrupt(&self, enable: bool) {
        self.write(if enable { INTENSET } else { INTENCLR }, INT_ENDRX);
    }
}
