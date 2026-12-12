//! The Ethernet controller of TI's Stellaris parts, as on the LM3S6965 (its datasheet's chapter 15), which QEMU's
//! `lm3s6965evb` models as `stellaris_enet`: Zephyr's `eth_stellaris`. A MAC and a PHY with no DMA: a frame goes
//! out through a 2 KiB transmit FIFO, a word at a time, and comes in through a 2 KiB receive FIFO that holds as
//! many frames as fit, each after a word whose low half is its length.
//!
//! The length the receive FIFO gives is the whole of what it holds of the frame: those two bytes, the frame and
//! its check sequence. It's where the next frame starts, so it's believed as far as the FIFO's 2 KiB go: a frame
//! that's no Ethernet frame this takes, too short, or longer than it, as a VLAN-tagged one of 1518 bytes is, is
//! read out a word at a time and counted as dropped, and the frames behind it are kept. Only a length the FIFO
//! couldn't hold, shorter than the length word and check sequence or longer than 2 KiB, means it's lost its place;
//! then nothing after can be found, so it's emptied, rather than reading whatever the length says into a frame.
//!
//! RXINT stays raised while NP says a frame is waiting, acknowledged or not, so the handler masks it, as
//! StellarisWare's does, and `receive` unmasks it once NP is zero, then looks at NP again, as a frame may have come
//! between. A receive error (RXER) is the FIFO's, and empties it, as Zephyr's driver does.

use super::{Counts, FrameError, MAX_FRAME, MIN_FRAME, StartError, usable_mac};
use crate::regs::Regs;

/// RIS when read, IACK when written.
pub const RIS_IACK: usize = 0x00;
pub const IM: usize = 0x04;
pub const RCTL: usize = 0x08;
pub const TCTL: usize = 0x0c;
pub const DATA: usize = 0x10;
pub const IA0: usize = 0x14;
pub const IA1: usize = 0x18;
pub const THR: usize = 0x1c;
pub const MCTL: usize = 0x20;
pub const MDV: usize = 0x24;
pub const MTXD: usize = 0x2c;
pub const MRXD: usize = 0x30;
/// How many frames are in the receive FIFO.
pub const NP: usize = 0x34;
pub const TR: usize = 0x38;

pub const INT_RX: u32 = 1 << 0;
pub const INT_TXER: u32 = 1 << 1;
pub const INT_TXEMP: u32 = 1 << 2;
/// A frame that didn't fit in the receive FIFO, and was lost.
pub const INT_FOV: u32 = 1 << 3;
pub const INT_RXER: u32 = 1 << 4;
pub const INT_MD: u32 = 1 << 5;
pub const INT_PHY: u32 = 1 << 6;
pub const INT_ALL: u32 = 0x7f;
/// What it asks to be interrupted for: a frame, and one lost or in error, which it counts.
pub const INTERRUPTS: u32 = INT_RX | INT_FOV | INT_RXER;

pub const RCTL_RXEN: u32 = 1 << 0;
/// All multicast frames.
pub const RCTL_AMUL: u32 = 1 << 1;
pub const RCTL_PRMS: u32 = 1 << 2;
/// Frames with a bad check sequence turned away.
pub const RCTL_BADCRC: u32 = 1 << 3;
pub const RCTL_RSTFIFO: u32 = 1 << 4;
pub const TCTL_TXEN: u32 = 1 << 0;
/// Short frames padded out to 60 bytes.
pub const TCTL_PADEN: u32 = 1 << 1;
/// The check sequence added by the MAC.
pub const TCTL_CRC: u32 = 1 << 2;
pub const TCTL_DUPLEX: u32 = 1 << 3;
/// The transmit threshold that leaves sending to TR alone, as reset leaves it.
pub const THR_OFF: u32 = 0x3f;
pub const TR_NEWTX: u32 = 1 << 0;

/// The receive FIFO's length word counts itself, and the check sequence after the frame.
const LENGTH_BYTES: usize = 2;
const FCS: usize = 4;
/// What the receive FIFO holds of a frame, of the shortest to the longest this takes.
pub const RX_LENGTHS: core::ops::RangeInclusive<usize> =
    LENGTH_BYTES + MIN_FRAME + FCS..=LENGTH_BYTES + MAX_FRAME + FCS;
/// The receive FIFO's size: a length up to this is where the next frame starts, even of a frame not taken.
pub const RX_FIFO_BYTES: usize = 2048;

pub struct Stellaris<R: Regs> {
    regs: R,
    mac: [u8; 6],
    counts: Counts,
    /// Times the receive FIFO was emptied for a length that couldn't be, or for a receive error.
    pub resyncs: u32,
}

impl<R: Regs> Stellaris<R> {
    /// Stops it, empties its receive FIFO, gives it an address, and starts it both ways, with short frames padded,
    /// the check sequence added and taken off, and all multicast frames let in. The part has no address of its own:
    /// reset leaves IA0 and IA1 zero, and TI's boards keep one in flash for software to copy. So one already there,
    /// given by a boot loader or by QEMU's `-nic`, is kept, and otherwise it's `configured`, the devicetree's, as
    /// Zephyr's always has it.
    pub fn start(mut regs: R, configured: [u8; 6]) -> Result<Self, StartError> {
        let low = regs.read(IA0).to_le_bytes();
        let high = regs.read(IA1).to_le_bytes();
        let found = [low[0], low[1], low[2], low[3], high[0], high[1]];
        let mac = if usable_mac(found) { found } else { configured };
        if !usable_mac(mac) {
            return Err(StartError::NotResponding);
        }
        regs.write(IM, 0);
        regs.write(RIS_IACK, INT_ALL);
        regs.write(RCTL, 0);
        regs.write(TCTL, 0);
        regs.write(RCTL, RCTL_RSTFIFO);
        let [a, b, c, d, e, f] = mac;
        regs.write(IA0, u32::from_le_bytes([a, b, c, d]));
        regs.write(IA1, u32::from_le_bytes([e, f, 0, 0]));
        regs.write(THR, THR_OFF);
        let transmit = TCTL_TXEN | TCTL_PADEN | TCTL_CRC | TCTL_DUPLEX;
        regs.write(TCTL, transmit);
        // A controller that isn't there reads back nothing of what it was given.
        if regs.read(TCTL) != transmit {
            return Err(StartError::NotResponding);
        }
        regs.write(RCTL, RCTL_RXEN | RCTL_AMUL | RCTL_BADCRC);
        regs.write(IM, INTERRUPTS);
        Ok(Self {
            regs,
            mac,
            counts: Counts::default(),
            resyncs: 0,
        })
    }

    pub fn mac(&self) -> [u8; 6] {
        self.mac
    }

    pub fn counts(&self) -> Counts {
        self.counts
    }

    pub fn regs(&mut self) -> &mut R {
        &mut self.regs
    }

    /// Hands over a frame and asks for it to go, without waiting for it to: the transmit FIFO holds one frame,
    /// so while the last is still going, it's `Full`.
    pub fn send(&mut self, frame: &[u8]) -> Result<(), FrameError> {
        if !(MIN_FRAME..=MAX_FRAME).contains(&frame.len()) {
            return Err(FrameError::BadLength);
        }
        if self.regs.read(TR) & TR_NEWTX != 0 {
            return Err(FrameError::Full);
        }
        // The first word has the length of what's after the header, then the destination's first two bytes.
        let payload = (frame.len() - 14) as u16;
        let [low, high] = payload.to_le_bytes();
        self.regs
            .write(DATA, u32::from_le_bytes([low, high, frame[0], frame[1]]));
        for chunk in frame[2..].chunks(4) {
            let mut word = [0; 4];
            word[..chunk.len()].copy_from_slice(chunk);
            self.regs.write(DATA, u32::from_le_bytes(word));
        }
        self.regs.write(TR, TR_NEWTX);
        self.counts.sent += 1;
        Ok(())
    }

    /// Takes a frame that has come, if there is one. It doesn't wait. With none left, its interrupt is unmasked.
    pub fn receive(&mut self, buffer: &mut [u8]) -> Result<Option<usize>, FrameError> {
        loop {
            if self.waiting() == 0 {
                self.mask_rx(false);
                // One may have come since NP was looked at, before the interrupt could say so.
                if self.waiting() == 0 {
                    return Ok(None);
                }
                self.mask_rx(true);
            }
            let first = self.regs.read(DATA).to_le_bytes();
            let in_fifo = usize::from(u16::from_le_bytes([first[0], first[1]]));
            if !(LENGTH_BYTES + FCS..=RX_FIFO_BYTES).contains(&in_fifo) {
                self.reset_rx();
                continue;
            }
            let words = in_fifo.div_ceil(4);
            if !RX_LENGTHS.contains(&in_fifo) {
                self.skip(words);
                continue;
            }
            let length = in_fifo - LENGTH_BYTES - FCS;
            if length > buffer.len() {
                self.skip(words);
                return Err(FrameError::TooSmall);
            }
            // The first word's other half is the frame's first two bytes; the check sequence's words come out too,
            // and only the frame's bytes are kept.
            buffer[..2].copy_from_slice(&first[2..]);
            let mut at = 2;
            for _ in 1..words {
                let word = self.regs.read(DATA).to_le_bytes();
                let take = length.saturating_sub(at).min(4);
                buffer[at..at + take].copy_from_slice(&word[..take]);
                at += take;
            }
            self.counts.received += 1;
            return Ok(Some(length));
        }
    }

    fn waiting(&mut self) -> u32 {
        self.regs.read(NP) & 0x3f
    }

    fn mask_rx(&mut self, masked: bool) {
        let mask = self.regs.read(IM);
        self.regs.write(IM, if masked { mask & !INT_RX } else { mask | INT_RX });
    }

    /// The rest of a frame not taken, whose first word has been read, read out and dropped.
    fn skip(&mut self, words: usize) {
        for _ in 1..words {
            let _ = self.regs.read(DATA);
        }
        self.counts.dropped += 1;
    }

    /// Empties the receive FIFO, which has lost its place or had an error: receiving stopped, the FIFO reset, and
    /// started again.
    pub fn reset_rx(&mut self) {
        let control = RCTL_AMUL | RCTL_BADCRC;
        self.regs.write(RCTL, control);
        self.regs.write(RCTL, control | RCTL_RSTFIFO);
        self.regs.write(RCTL, control | RCTL_RXEN);
        self.counts.dropped += 1;
        self.resyncs += 1;
    }
}

/// What its interrupt was for, acknowledged. Zero means it wasn't this controller's. A frame's interrupt is masked
/// as well, as RXINT stays raised while one waits, until `receive` has taken them all.
pub fn take_interrupt(regs: &mut impl Regs) -> u32 {
    let mask = regs.read(IM);
    let causes = regs.read(RIS_IACK) & mask;
    if causes & INT_RX != 0 {
        regs.write(IM, mask & !INT_RX);
    }
    regs.write(RIS_IACK, causes);
    causes
}

#[cfg(test)]
mod tests;
