//! The UART of TI's Stellaris parts, as on the LM3S6965: Zephyr's `uart_stellaris`. It's Arm's PL011 with
//! Luminary's identification registers, at the same offsets, so QEMU's `lm3s6965evb` models it by its PL011
//! (`pl011_luminary`). What the datasheet (LM3S6965, chapter 13) says to do with it is here, over any
//! [`Regs`], and tested against a model of it on the host; `hermes_drivers::serial::stellaris` opens the real
//! registers.
//!
//! Where Zephyr's leaves the FIFOs off, these turn them on, 16 bytes each way, so that a burst of input waits
//! there rather than being lost a byte at a time. A full receive FIFO with another byte coming is an overrun:
//! the FIFO's bytes are kept, the one coming is lost, and the next byte read says so, with OE in its data word,
//! RSR's OE and the OE interrupt. A byte read with OE is itself good, so it's kept, and reading stops there to say
//! one was lost; a byte with a framing, parity or break error is dropped. Both are cleared by writing ECR, and
//! the interrupt by ICR, or the overrun interrupt would stay raised.

use crate::regs::Regs;
use crate::uart::RxStop;

pub const DR: usize = 0x00;
/// RSR when read, ECR when written: errors since it was last cleared.
pub const RSR_ECR: usize = 0x04;
pub const FR: usize = 0x18;
pub const IBRD: usize = 0x24;
pub const FBRD: usize = 0x28;
pub const LCRH: usize = 0x2c;
pub const CTL: usize = 0x30;
pub const IFLS: usize = 0x34;
pub const IM: usize = 0x38;
pub const RIS: usize = 0x3c;
pub const MIS: usize = 0x40;
pub const ICR: usize = 0x44;

pub const FR_BUSY: u32 = 1 << 3;
pub const FR_RXFE: u32 = 1 << 4;
pub const FR_TXFF: u32 = 1 << 5;
pub const FR_RXFF: u32 = 1 << 6;
pub const FR_TXFE: u32 = 1 << 7;
pub const LCRH_FEN: u32 = 1 << 4;
/// Eight data bits: WLEN.
pub const LCRH_WLEN_8: u32 = 0b11 << 5;
pub const CTL_UARTEN: u32 = 1 << 0;
pub const CTL_TXE: u32 = 1 << 8;
pub const CTL_RXE: u32 = 1 << 9;

pub const INT_RX: u32 = 1 << 4;
pub const INT_TX: u32 = 1 << 5;
/// Bytes in the receive FIFO that have sat there for 32 bit periods.
pub const INT_RT: u32 = 1 << 6;
pub const INT_FE: u32 = 1 << 7;
pub const INT_PE: u32 = 1 << 8;
pub const INT_BE: u32 = 1 << 9;
pub const INT_OE: u32 = 1 << 10;
pub const INT_ERRORS: u32 = INT_FE | INT_PE | INT_BE | INT_OE;
pub const INT_ALL: u32 = 0x7f0;
/// What a receiver driven by interrupts asks for: bytes, bytes left waiting, and an overrun.
pub const INT_RECEIVE: u32 = INT_RX | INT_RT | INT_OE;

pub const DR_FE: u32 = 1 << 8;
pub const DR_PE: u32 = 1 << 9;
pub const DR_BE: u32 = 1 << 10;
pub const DR_OE: u32 = 1 << 11;
pub const DR_ERRORS: u32 = DR_FE | DR_PE | DR_BE | DR_OE;

/// Bytes each FIFO holds.
pub const FIFO: usize = 16;

/// IBRD and FBRD for `baud` from a UART clock of `clock`: the divisor is `clock / (16 * baud)`, its whole part in
/// IBRD and its fraction in 64ths, rounded to the nearest, in FBRD, as the datasheet's 13.3.2 works it out.
pub const fn divisors(clock: u32, baud: u32) -> (u32, u32) {
    let divisor = 16 * baud as u64;
    let whole = clock as u64 / divisor;
    let fraction = ((clock as u64 % divisor) * 128 / divisor).div_ceil(2);
    if fraction == 64 {
        ((whole + 1) as u32, 0)
    } else {
        (whole as u32, fraction as u32)
    }
}

/// Starts it at `baud`, 8 data bits, no parity, one stop bit, with both FIFOs on and every interrupt masked: in
/// the datasheet's order, disabled while it's changed, and LCRH written after the divisors, which is what makes
/// them take.
pub fn start(regs: &mut impl Regs, clock: u32, baud: u32) {
    regs.write(CTL, 0);
    regs.write(IM, 0);
    // Turning the FIFOs off empties them, of anything left from before.
    regs.write(LCRH, 0);
    let (whole, fraction) = divisors(clock, baud);
    regs.write(IBRD, whole);
    regs.write(FBRD, fraction);
    regs.write(LCRH, LCRH_WLEN_8 | LCRH_FEN);
    // Receive and transmit levels both at an eighth: 2 bytes.
    regs.write(IFLS, 0);
    regs.write(RSR_ECR, 0);
    regs.write(ICR, INT_ALL);
    regs.write(CTL, CTL_UARTEN | CTL_TXE | CTL_RXE);
}

/// What a data word says went wrong with its byte, as [`RxStop`], in the order the datasheet gives them: an
/// overrun first, as one byte can have several.
fn error_of(word: u32) -> Option<RxStop> {
    if word & DR_OE != 0 {
        Some(RxStop::Overrun)
    } else if word & DR_BE != 0 {
        Some(RxStop::Break)
    } else if word & DR_PE != 0 {
        Some(RxStop::Parity)
    } else if word & DR_FE != 0 {
        Some(RxStop::Framing)
    } else {
        None
    }
}

/// Clears what's been said of errors: RSR by ECR, and their interrupts.
fn clear_errors(regs: &mut impl Regs) {
    regs.write(RSR_ECR, 0);
    regs.write(ICR, INT_ERRORS);
}

/// What's arrived, as far as `buf` goes, and what went wrong if reading stopped for it. A byte that came with an
/// overrun is good and is kept, and the overrun is said after it; one with a framing, parity or break error is
/// dropped there.
pub fn read_fifo(regs: &mut impl Regs, buf: &mut [u8]) -> (usize, Option<RxStop>) {
    let mut count = 0;
    while count < buf.len() && regs.read(FR) & FR_RXFE == 0 {
        let word = regs.read(DR);
        let Some(error) = error_of(word) else {
            buf[count] = word as u8;
            count += 1;
            continue;
        };
        clear_errors(regs);
        if error == RxStop::Overrun {
            buf[count] = word as u8;
            count += 1;
        }
        return (count, Some(error));
    }
    (count, None)
}

/// The next byte that's arrived, if one has, for polling: errors are cleared and passed over, and the byte with
/// an overrun kept, as [`read_fifo`] does.
pub fn poll_in(regs: &mut impl Regs) -> Option<u8> {
    loop {
        let mut byte = [0];
        match read_fifo(regs, &mut byte) {
            (1, _) => return Some(byte[0]),
            (_, Some(_)) => continue,
            (_, None) => return None,
        }
    }
}

/// As much of `data` as the transmit FIFO has room for, saying how much: what the transmitter last said is
/// cleared first, as it's been dealt with, and writing more is what sets it off again.
pub fn fifo_fill(regs: &mut impl Regs, data: &[u8]) -> usize {
    regs.write(ICR, INT_TX);
    let mut count = 0;
    while count < data.len().min(FIFO) && regs.read(FR) & FR_TXFF == 0 {
        regs.write(DR, u32::from(data[count]));
        count += 1;
    }
    count
}

/// Sets or clears `bits` of the interrupt mask, leaving the rest.
pub fn mask(regs: &mut impl Regs, bits: u32, enable: bool) {
    let mask = regs.read(IM);
    regs.write(IM, if enable { mask | bits } else { mask & !bits });
}

#[cfg(test)]
mod tests;
