//! SMSC's LAN9118 family, as on Arm's MPS2 FPGA images, whose LAN9220 QEMU models as a LAN9118. There's no DMA:
//! a frame goes into the transmit data FIFO, a word at a time after two command words, and comes out of the
//! receive data FIFO the same way, after its status from the receive status FIFO says how long it is. Its MAC's
//! own registers are behind two of the chip's, a command and a data register, and its PHY's behind two of the
//! MAC's.
//!
//! Every frame sent asks for no status, as nothing waits for one: the transmit status FIFO's let overrun, as
//! TX_CFG's TXSAO allows, so that a full one never stops the chip sending.

use super::{Counts, FrameError, MAX_FRAME, MIN_FRAME, StartError, usable_mac};
use crate::regs::Regs;

pub const RX_DATA_FIFO: usize = 0x00;
pub const TX_DATA_FIFO: usize = 0x20;
pub const RX_STATUS_FIFO: usize = 0x40;
pub const ID_REV: usize = 0x50;
pub const IRQ_CFG: usize = 0x54;
pub const INT_STS: usize = 0x58;
pub const INT_EN: usize = 0x5c;
pub const BYTE_TEST: usize = 0x64;
pub const FIFO_INT: usize = 0x68;
pub const RX_CFG: usize = 0x6c;
pub const TX_CFG: usize = 0x70;
pub const HW_CFG: usize = 0x74;
pub const RX_DP_CTRL: usize = 0x78;
pub const RX_FIFO_INF: usize = 0x7c;
pub const TX_FIFO_INF: usize = 0x80;
pub const PMT_CTRL: usize = 0x84;
pub const MAC_CSR_CMD: usize = 0xa4;
pub const MAC_CSR_DATA: usize = 0xa8;

/// What the byte test register always reads, whichever way round the bus is.
pub const BYTE_TEST_VALUE: u32 = 0x8765_4321;
/// The family's ID in the top half of ID_REV: LAN9118 to LAN9221.
pub const ID_MASK: u32 = 0xff00_0000;
pub const ID_FAMILY: u32 = 0x0100_0000;
pub const HW_CFG_SOFT_RESET: u32 = 1 << 0;
pub const PMT_CTRL_READY: u32 = 1 << 0;
pub const IRQ_CFG_ENABLE: u32 = 1 << 8;
/// Active high and push-pull, as an NVIC's input wants it.
pub const IRQ_CFG_ACTIVE_HIGH: u32 = 1 << 4 | 1 << 0;
pub const INT_RSFL: u32 = 1 << 3;
pub const INT_RXE: u32 = 1 << 14;
pub const INT_PHY: u32 = 1 << 18;
pub const INT_RXSTOP: u32 = 1 << 24;
/// What it asks to be interrupted for: a frame's status in the receive status FIFO.
pub const INTERRUPTS: u32 = INT_RSFL;
pub const INT_ALL: u32 = 0xffff_ffff;
pub const TX_CFG_ON: u32 = 1 << 1;
pub const TX_CFG_STATUS_OVERRUN: u32 = 1 << 2;
pub const RX_DP_FAST_FORWARD: u32 = 1 << 31;

pub const MAC_CSR_BUSY: u32 = 1 << 31;
pub const MAC_CSR_READ: u32 = 1 << 30;
pub const MAC_CR: u8 = 1;
pub const MAC_ADDRH: u8 = 2;
pub const MAC_ADDRL: u8 = 3;
pub const MAC_HASHH: u8 = 4;
pub const MAC_HASHL: u8 = 5;
pub const MAC_MII_ACC: u8 = 6;
pub const MAC_MII_DATA: u8 = 7;
pub const MAC_CR_RXEN: u32 = 1 << 2;
pub const MAC_CR_TXEN: u32 = 1 << 3;
/// Multicast frames by the hash filter, unicast ones by the address: HPFILT.
pub const MAC_CR_HASH_MULTICAST: u32 = 1 << 13;
pub const MAC_CR_PROMISCUOUS: u32 = 1 << 18;
pub const MAC_CR_MULTICAST_PASS: u32 = 1 << 19;
pub const MAC_CR_FULL_DUPLEX: u32 = 1 << 20;
const MII_BUSY: u32 = 1 << 0;
/// Its PHY, inside the chip, is at address 1.
const MII_PHY: u32 = 1 << 11;
const MII_REGISTER_SHIFT: u32 = 6;
pub const PHY_STATUS: u8 = 1;
pub const PHY_LINK: u16 = 1 << 2;

const TX_COMMAND_A_FIRST: u32 = 1 << 13;
const TX_COMMAND_A_LAST: u32 = 1 << 12;
/// A receive status: the frame's length, with its check sequence, and that something was wrong with it.
const RX_STATUS_LENGTH_SHIFT: u32 = 16;
const RX_STATUS_LENGTH: u32 = 0x3fff;
const RX_STATUS_ERROR: u32 = 1 << 15;
/// Its check sequence, which comes in the FIFO after the frame.
const FCS: usize = 4;

/// How many times to look for the chip to have done something before giving up.
pub const POLLS: u32 = 100_000;

pub struct Lan9118<R> {
    regs: R,
    mac: [u8; 6],
    counts: Counts,
}

fn mac_wait(regs: &mut impl Regs) -> Option<()> {
    (0..POLLS)
        .any(|_| regs.read(MAC_CSR_CMD) & MAC_CSR_BUSY == 0)
        .then_some(())
}

/// One of the MAC's registers.
/// The bit of the 64-bit hash filter an address is let in by: the top six bits of the Ethernet CRC of the
/// address, worked most significant bit first, with no final inversion, as Linux's `ether_crc` and QEMU's
/// `net_crc32` do it. Bit 5 says which of HASHH and HASHL.
pub fn hash_index(mac: [u8; 6]) -> u32 {
    let mut crc = u32::MAX;
    for byte in mac {
        for bit in 0..8 {
            let top = crc >> 31;
            crc <<= 1;
            if top ^ u32::from(byte >> bit & 1) != 0 {
                crc ^= 0x04c1_1db7;
            }
        }
    }
    crc >> 26
}

pub fn mac_read(regs: &mut impl Regs, register: u8) -> Option<u32> {
    mac_wait(regs)?;
    regs.write(MAC_CSR_CMD, MAC_CSR_BUSY | MAC_CSR_READ | u32::from(register));
    mac_wait(regs)?;
    Some(regs.read(MAC_CSR_DATA))
}

pub fn mac_write(regs: &mut impl Regs, register: u8, value: u32) -> Option<()> {
    mac_wait(regs)?;
    regs.write(MAC_CSR_DATA, value);
    regs.write(MAC_CSR_CMD, MAC_CSR_BUSY | u32::from(register));
    mac_wait(regs)
}

/// One of its PHY's registers.
pub fn phy_read(regs: &mut impl Regs, register: u8) -> Option<u16> {
    for _ in 0..POLLS {
        if mac_read(regs, MAC_MII_ACC)? & MII_BUSY == 0 {
            break;
        }
    }
    mac_write(
        regs,
        MAC_MII_ACC,
        MII_PHY | u32::from(register) << MII_REGISTER_SHIFT | MII_BUSY,
    )?;
    for _ in 0..POLLS {
        if mac_read(regs, MAC_MII_ACC)? & MII_BUSY == 0 {
            return mac_read(regs, MAC_MII_DATA).map(|value| value as u16);
        }
    }
    None
}

impl<R: Regs> Lan9118<R> {
    /// Checks it's there, resets it, and turns on its MAC both ways. Its address is the one its EEPROM loaded,
    /// which QEMU's model has, or else `configured`.
    pub fn start(mut regs: R, configured: [u8; 6]) -> Result<Self, StartError> {
        if regs.read(BYTE_TEST) != BYTE_TEST_VALUE || regs.read(ID_REV) & ID_MASK != ID_FAMILY {
            return Err(StartError::NotResponding);
        }
        regs.write(HW_CFG, HW_CFG_SOFT_RESET);
        let reset = (0..POLLS).any(|_| regs.read(HW_CFG) & HW_CFG_SOFT_RESET == 0)
            && (0..POLLS).any(|_| regs.read(PMT_CTRL) & PMT_CTRL_READY != 0);
        if !reset {
            return Err(StartError::NotResponding);
        }
        regs.write(INT_EN, 0);
        regs.write(INT_STS, INT_ALL);
        let low = mac_read(&mut regs, MAC_ADDRL)
            .ok_or(StartError::NotResponding)?
            .to_le_bytes();
        let high = mac_read(&mut regs, MAC_ADDRH)
            .ok_or(StartError::NotResponding)?
            .to_le_bytes();
        let found = [low[0], low[1], low[2], low[3], high[0], high[1]];
        let mac = if usable_mac(found) { found } else { configured };
        if !usable_mac(mac) {
            return Err(StartError::NotResponding);
        }
        let [a, b, c, d, e, f] = mac;
        mac_write(&mut regs, MAC_ADDRL, u32::from_le_bytes([a, b, c, d])).ok_or(StartError::NotResponding)?;
        mac_write(&mut regs, MAC_ADDRH, u32::from_le_bytes([e, f, 0, 0])).ok_or(StartError::NotResponding)?;
        // Frames to it and broadcasts, and every multicast one until `set_multicast` says which.
        let control = MAC_CR_RXEN | MAC_CR_TXEN | MAC_CR_FULL_DUPLEX | MAC_CR_MULTICAST_PASS;
        mac_write(&mut regs, MAC_CR, control).ok_or(StartError::NotResponding)?;
        regs.write(TX_CFG, TX_CFG_ON | TX_CFG_STATUS_OVERRUN);
        regs.write(RX_CFG, 0);
        // An interrupt as soon as there's one frame's status.
        let levels = regs_fifo_int(&mut regs);
        regs.write(FIFO_INT, levels);
        regs.write(IRQ_CFG, IRQ_CFG_ENABLE | IRQ_CFG_ACTIVE_HIGH);
        regs.write(INT_EN, INTERRUPTS);
        Ok(Self {
            regs,
            mac,
            counts: Counts::default(),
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

    /// Lets in frames to these multicast addresses, by the hash filter, and others that hash the same, or with
    /// none given, every multicast frame. Fails only if the chip stops answering.
    pub fn set_multicast(&mut self, groups: Option<&[[u8; 6]]>) -> Option<()> {
        let control = mac_read(&mut self.regs, MAC_CR)? & !(MAC_CR_MULTICAST_PASS | MAC_CR_HASH_MULTICAST);
        let Some(groups) = groups else {
            return mac_write(&mut self.regs, MAC_CR, control | MAC_CR_MULTICAST_PASS);
        };
        let hash = groups.iter().fold(0u64, |hash, &mac| hash | 1 << hash_index(mac));
        mac_write(&mut self.regs, MAC_HASHH, (hash >> 32) as u32)?;
        mac_write(&mut self.regs, MAC_HASHL, hash as u32)?;
        mac_write(&mut self.regs, MAC_CR, control | MAC_CR_HASH_MULTICAST)
    }

    pub fn link_up(&mut self) -> bool {
        phy_read(&mut self.regs, PHY_STATUS).is_some_and(|status| status & PHY_LINK != 0)
    }

    /// Hands over a frame, and doesn't wait for it to go: it's all in the FIFO when this returns.
    pub fn send(&mut self, frame: &[u8]) -> Result<(), FrameError> {
        if !(MIN_FRAME..=MAX_FRAME).contains(&frame.len()) {
            return Err(FrameError::BadLength);
        }
        let words = frame.len().div_ceil(4) + 2;
        // Free space in its data FIFO, in bytes.
        if (self.regs.read(TX_FIFO_INF) & 0xffff) < (4 * words) as u32 {
            return Err(FrameError::Full);
        }
        let length = frame.len() as u32;
        self.regs
            .write(TX_DATA_FIFO, TX_COMMAND_A_FIRST | TX_COMMAND_A_LAST | length);
        self.regs.write(TX_DATA_FIFO, length);
        for chunk in frame.chunks(4) {
            let mut word = [0; 4];
            word[..chunk.len()].copy_from_slice(chunk);
            self.regs.write(TX_DATA_FIFO, u32::from_le_bytes(word));
        }
        self.counts.sent += 1;
        Ok(())
    }

    /// Takes a frame that has come, if there is one. It doesn't wait.
    pub fn receive(&mut self, buffer: &mut [u8]) -> Result<Option<usize>, FrameError> {
        loop {
            if self.regs.read(RX_FIFO_INF) >> 16 & 0xff == 0 {
                return Ok(None);
            }
            let status = self.regs.read(RX_STATUS_FIFO);
            let with_fcs = (status >> RX_STATUS_LENGTH_SHIFT & RX_STATUS_LENGTH) as usize;
            let words = with_fcs.div_ceil(4);
            let length = with_fcs.saturating_sub(FCS);
            let bad = status & RX_STATUS_ERROR != 0 || !(MIN_FRAME..=MAX_FRAME).contains(&length);
            if bad || length > buffer.len() {
                self.drop_frame(words);
                self.counts.dropped += 1;
                if bad {
                    continue;
                }
                return Err(FrameError::TooSmall);
            }
            // All of its words come out, the check sequence's too, and only the frame's bytes are kept.
            let mut at = 0;
            for _ in 0..words {
                let word = self.regs.read(RX_DATA_FIFO).to_le_bytes();
                let take = (length - at).min(4);
                buffer[at..at + take].copy_from_slice(&word[..take]);
                at += take;
            }
            self.counts.received += 1;
            return Ok(Some(length));
        }
    }

    /// Throws away a frame's words, by fast-forwarding past four or more, as the datasheet says to, and reading
    /// fewer.
    fn drop_frame(&mut self, words: usize) {
        if words >= 4 {
            self.regs.write(RX_DP_CTRL, RX_DP_FAST_FORWARD);
            for _ in 0..POLLS {
                if self.regs.read(RX_DP_CTRL) & RX_DP_FAST_FORWARD == 0 {
                    return;
                }
            }
        } else {
            for _ in 0..words {
                let _ = self.regs.read(RX_DATA_FIFO);
            }
        }
    }
}

/// FIFO_INT with its receive status level at 0, so that one status is enough, and the rest as reset left it.
fn regs_fifo_int(regs: &mut impl Regs) -> u32 {
    regs.read(FIFO_INT) & !0xff
}

/// What its interrupt was for, cleared. Zero means it wasn't this chip's.
pub fn take_interrupt(regs: &mut impl Regs) -> u32 {
    let causes = regs.read(INT_STS) & regs.read(INT_EN);
    regs.write(INT_STS, causes);
    causes
}

#[cfg(test)]
mod tests;
