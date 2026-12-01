//! Cadence's GEM, as on the FU540, the Zynq-7000 and the ZynqMP. Each way has a ring of two-word descriptors in
//! memory, with a bit in each saying whose it is, and the controller keeps its own place in each ring: there's
//! no head or tail register. A frame is one descriptor, with a buffer of [`BUFFER`] bytes each.
//!
//! **Receiving.** A descriptor is the controller's while its ownership bit is clear, and it sets it once it's
//! written a frame there. Given back, the bit's cleared again. QEMU's model only looks at a descriptor again
//! after a frame or a write to NWCTRL that enables receiving, so one it found taken stays taken to it, as
//! "buffer not available", until then: having given back what it was waiting for, this writes NWCTRL again,
//! as Linux's macb does on that interrupt.
//!
//! **Sending.** A descriptor is the controller's once its used bit is cleared, and it sets it on the first
//! descriptor of each frame it's sent. It's told to look by NWCTRL's start bit, and goes until it finds one
//! that's used, which the next to fill always is, as the ring's never full to the last.
//!
//! **Queues.** The ZynqMP's has more than one queue each way, which QEMU's model sends from and takes into, from
//! wherever their pointers point: those are pointed at a descriptor of their own that's always used and owned,
//! so that nothing comes from or goes to them.

use super::{Counts, FrameError, MAX_FRAME, MIN_FRAME, StartError, usable_mac};
use crate::regs::Regs;
use crate::virtio::SharedMemory;

pub const RX_RING: usize = 32;
pub const TX_RING: usize = 16;
const DESCRIPTOR: usize = 8;
/// A receive buffer's size, which is set in units of 64 bytes.
pub const BUFFER: usize = 1536;

const RX_RING_AT: usize = 0;
const TX_RING_AT: usize = RX_RING_AT + RX_RING * DESCRIPTOR;
/// A descriptor each way for the queues that aren't used.
const IDLE_TX_AT: usize = TX_RING_AT + TX_RING * DESCRIPTOR;
const IDLE_RX_AT: usize = IDLE_TX_AT + DESCRIPTOR;
const RX_BUFFERS_AT: usize = (IDLE_RX_AT + DESCRIPTOR).next_multiple_of(64);
const TX_BUFFERS_AT: usize = RX_BUFFERS_AT + RX_RING * BUFFER;
/// How much shared memory one needs.
pub const MEMORY: usize = TX_BUFFERS_AT + TX_RING * BUFFER;

pub const NWCTRL: usize = 0x000;
pub const NWCFG: usize = 0x004;
pub const DMACFG: usize = 0x010;
pub const TXSTATUS: usize = 0x014;
pub const RXQBASE: usize = 0x018;
pub const TXQBASE: usize = 0x01c;
pub const RXSTATUS: usize = 0x020;
pub const ISR: usize = 0x024;
pub const IER: usize = 0x028;
pub const IDR: usize = 0x02c;
pub const HASHLO: usize = 0x080;
pub const HASHHI: usize = 0x084;
pub const SPADDR1LO: usize = 0x088;
pub const SPADDR1HI: usize = 0x08c;
/// Which queues there are past the first, as bits 1 to 15.
pub const DESCONF6: usize = 0x294;
pub const TRANSMIT_Q1_PTR: usize = 0x440;
pub const RECEIVE_Q1_PTR: usize = 0x480;
/// How many queues past the first there can be.
pub const MAX_EXTRA_QUEUES: usize = 15;

pub const NWCTRL_RX_ENABLE: u32 = 1 << 2;
pub const NWCTRL_TX_ENABLE: u32 = 1 << 3;
pub const NWCTRL_MANAGEMENT_ENABLE: u32 = 1 << 4;
pub const NWCTRL_CLEAR_STATISTICS: u32 = 1 << 5;
pub const NWCTRL_TX_START: u32 = 1 << 9;
pub const NWCFG_SPEED_100: u32 = 1 << 0;
pub const NWCFG_FULL_DUPLEX: u32 = 1 << 1;
pub const NWCFG_MULTICAST_HASH: u32 = 1 << 6;
pub const NWCFG_RX_1536: u32 = 1 << 8;
pub const NWCFG_FCS_REMOVE: u32 = 1 << 17;
/// Its MDC divider and bus width, which reset leaves right for the board.
const NWCFG_KEEP: u32 = 0x7 << 18 | 0x3 << 21;
pub const DMACFG_RX_BUFFER_SHIFT: u32 = 16;
/// Its packet buffers full size, and bursts of 16.
pub const DMACFG_BASE: u32 = 0x3 << 8 | 1 << 10 | 0x10;
pub const RXSTATUS_BUFFER_NOT_AVAILABLE: u32 = 1 << 0;
pub const RXSTATUS_ALL: u32 = 0xf;
pub const TXSTATUS_ALL: u32 = 0x1f7;
pub const ISR_RX_COMPLETE: u32 = 1 << 1;
pub const ISR_RX_USED: u32 = 1 << 2;
pub const ISR_TX_COMPLETE: u32 = 1 << 7;
pub const ISR_LINK_CHANGE: u32 = 1 << 9;
pub const ISR_RX_OVERRUN: u32 = 1 << 10;
pub const ISR_ALL: u32 = 0x07ff_ffff;
/// What it asks to be interrupted for: frames in, and running out of somewhere to put them.
pub const INTERRUPTS: u32 = ISR_RX_COMPLETE | ISR_RX_USED | ISR_RX_OVERRUN;

const RX_OWNED: u32 = 1 << 0;
const RX_WRAP: u32 = 1 << 1;
const RX_ADDRESS: u32 = !0x3;
const RX_LENGTH: u32 = 0x1fff;
const RX_START: u32 = 1 << 14;
const RX_END: u32 = 1 << 15;
const TX_LAST: u32 = 1 << 15;
const TX_WRAP: u32 = 1 << 30;
const TX_USED: u32 = 1 << 31;

/// A controller, set up and running.
pub struct Gem<R, M> {
    regs: R,
    memory: M,
    mac: [u8; 6],
    rx_next: usize,
    tx_next: usize,
    tx_clean: usize,
    counts: Counts,
    /// Whether descriptors coming are the rest of a frame in pieces.
    in_pieces: bool,
}

/// The bit of the 64-bit hash register an address is let in by: each of its six bits the exclusive-or of every
/// sixth bit of the address, from the first byte's least significant bit, as the GEM's manual says.
pub fn hash_index(mac: [u8; 6]) -> u32 {
    let [a, b, c, d, e, f] = mac;
    let address = u64::from_le_bytes([a, b, c, d, e, f, 0, 0]);
    (0..8).fold(0, |index, chunk| index ^ (address >> (6 * chunk)) as u32 & 0x3f)
}

impl<R: Regs, M: SharedMemory> Gem<R, M> {
    /// Stops it, sets it up, and starts it again. Its address is the one it has, which QEMU's model starts
    /// with, or else `configured`.
    pub fn start(mut regs: R, mut memory: M, configured: [u8; 6]) -> Result<Self, StartError> {
        let base = memory.base();
        if memory.size() < MEMORY || !base.is_multiple_of(64) || base + MEMORY as u64 > 1 << 32 {
            return Err(StartError::BadMemory);
        }
        regs.write(NWCTRL, 0);
        regs.write(NWCTRL, NWCTRL_CLEAR_STATISTICS | NWCTRL_MANAGEMENT_ENABLE);
        regs.write(IDR, ISR_ALL);
        let _ = regs.read(ISR);
        regs.write(TXSTATUS, TXSTATUS_ALL);
        regs.write(RXSTATUS, RXSTATUS_ALL);

        let low = regs.read(SPADDR1LO).to_le_bytes();
        let high = regs.read(SPADDR1HI).to_le_bytes();
        let found = [low[0], low[1], low[2], low[3], high[0], high[1]];
        let mac = if usable_mac(found) { found } else { configured };
        if !usable_mac(mac) {
            return Err(StartError::NotResponding);
        }
        // The low half first: writing the high one is what makes the address count.
        regs.write(SPADDR1LO, u32::from_le_bytes([mac[0], mac[1], mac[2], mac[3]]));
        regs.write(SPADDR1HI, u32::from_le_bytes([mac[4], mac[5], 0, 0]));
        // Every multicast frame comes in until `set_multicast` says otherwise.
        regs.write(HASHLO, u32::MAX);
        regs.write(HASHHI, u32::MAX);
        let config = regs.read(NWCFG) & NWCFG_KEEP;
        regs.write(
            NWCFG,
            config | NWCFG_SPEED_100 | NWCFG_FULL_DUPLEX | NWCFG_MULTICAST_HASH | NWCFG_RX_1536 | NWCFG_FCS_REMOVE,
        );
        regs.write(DMACFG, DMACFG_BASE | ((BUFFER / 64) as u32) << DMACFG_RX_BUFFER_SHIFT);

        for index in 0..RX_RING {
            arm_rx(&mut memory, base, index);
        }
        for index in 0..TX_RING {
            let address = base + (TX_BUFFERS_AT + index * BUFFER) as u64;
            let control = TX_USED | if index == TX_RING - 1 { TX_WRAP } else { 0 };
            memory.store32(TX_RING_AT + index * DESCRIPTOR, address as u32);
            memory.store32(TX_RING_AT + index * DESCRIPTOR + 4, control);
        }
        memory.store32(IDLE_TX_AT, 0);
        memory.store32(IDLE_TX_AT + 4, TX_USED | TX_WRAP);
        memory.store32(IDLE_RX_AT, RX_OWNED | RX_WRAP);
        memory.store32(IDLE_RX_AT + 4, 0);
        memory.barrier();

        regs.write(RXQBASE, (base + RX_RING_AT as u64) as u32);
        regs.write(TXQBASE, (base + TX_RING_AT as u64) as u32);
        let extra = regs.read(DESCONF6) >> 1;
        for queue in 0..MAX_EXTRA_QUEUES {
            if extra & 1 << queue != 0 {
                regs.write(TRANSMIT_Q1_PTR + 4 * queue, (base + IDLE_TX_AT as u64) as u32);
                regs.write(RECEIVE_Q1_PTR + 4 * queue, (base + IDLE_RX_AT as u64) as u32);
            }
        }
        regs.write(IER, INTERRUPTS);
        regs.write(NWCTRL, NWCTRL_MANAGEMENT_ENABLE | NWCTRL_RX_ENABLE | NWCTRL_TX_ENABLE);
        Ok(Self {
            regs,
            memory,
            mac,
            rx_next: 0,
            tx_next: 0,
            tx_clean: 0,
            counts: Counts::default(),
            in_pieces: false,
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

    /// Lets in frames to these multicast addresses, by the hash register, and others that hash the same, or
    /// with none given, every multicast frame.
    pub fn set_multicast(&mut self, groups: Option<&[[u8; 6]]>) {
        let hash = match groups {
            None => u64::MAX,
            Some(groups) => groups.iter().fold(0, |hash, &mac| hash | 1 << hash_index(mac)),
        };
        self.regs.write(HASHLO, hash as u32);
        self.regs.write(HASHHI, (hash >> 32) as u32);
    }

    fn reclaim(&mut self) {
        while self.tx_clean != self.tx_next {
            if self.memory.load32(TX_RING_AT + self.tx_clean * DESCRIPTOR + 4) & TX_USED == 0 {
                break;
            }
            self.tx_clean = (self.tx_clean + 1) % TX_RING;
        }
    }

    /// Hands over a frame to go, and doesn't wait for it to.
    pub fn send(&mut self, frame: &[u8]) -> Result<(), FrameError> {
        if !(MIN_FRAME..=MAX_FRAME).contains(&frame.len()) {
            return Err(FrameError::BadLength);
        }
        self.reclaim();
        let next = (self.tx_next + 1) % TX_RING;
        if next == self.tx_clean {
            return Err(FrameError::Full);
        }
        let index = self.tx_next;
        self.memory.write(TX_BUFFERS_AT + index * BUFFER, frame);
        let wrap = if index == TX_RING - 1 { TX_WRAP } else { 0 };
        // The buffer's in memory before the descriptor says it's the controller's, and both before it's told.
        self.memory.barrier();
        self.memory
            .store32(TX_RING_AT + index * DESCRIPTOR + 4, frame.len() as u32 | TX_LAST | wrap);
        self.memory.barrier();
        self.tx_next = next;
        let control = self.regs.read(NWCTRL);
        self.regs.write(NWCTRL, control | NWCTRL_TX_START);
        self.counts.sent += 1;
        Ok(())
    }

    /// Takes a frame that has come, if there is one, and gives its descriptor back. It doesn't wait.
    pub fn receive(&mut self, buffer: &mut [u8]) -> Result<Option<usize>, FrameError> {
        let mut kicked = false;
        loop {
            let at = RX_RING_AT + self.rx_next * DESCRIPTOR;
            if self.memory.load32(at) & RX_OWNED == 0 {
                // It may have stopped for want of a descriptor, which it won't look at again by itself.
                if !kicked && self.regs.read(RXSTATUS) & RXSTATUS_BUFFER_NOT_AVAILABLE != 0 {
                    kicked = true;
                    self.regs.write(RXSTATUS, RXSTATUS_BUFFER_NOT_AVAILABLE);
                    let control = self.regs.read(NWCTRL);
                    self.regs.write(NWCTRL, control | NWCTRL_RX_ENABLE);
                    continue;
                }
                return Ok(None);
            }
            self.memory.barrier();
            let status = self.memory.load32(at + 4);
            let length = (status & RX_LENGTH) as usize;
            let index = self.rx_next;
            let whole = status & RX_START != 0 && status & RX_END != 0;
            let rest_of_pieces = core::mem::replace(&mut self.in_pieces, status & RX_END == 0);
            let result = if rest_of_pieces || !whole || !(MIN_FRAME..=BUFFER).contains(&length) {
                self.counts.dropped += 1;
                None
            } else if length > buffer.len() {
                self.counts.dropped += 1;
                Some(Err(FrameError::TooSmall))
            } else {
                self.memory.read(RX_BUFFERS_AT + index * BUFFER, &mut buffer[..length]);
                self.counts.received += 1;
                Some(Ok(Some(length)))
            };
            let base = self.memory.base();
            self.memory.barrier();
            arm_rx(&mut self.memory, base, index);
            self.memory.barrier();
            self.rx_next = (index + 1) % RX_RING;
            if let Some(result) = result {
                return result;
            }
        }
    }
}

/// Gives a receive descriptor to the controller: its status first, then its address with the bit that says
/// it's the controller's again.
fn arm_rx(memory: &mut impl SharedMemory, base: u64, index: usize) {
    let at = RX_RING_AT + index * DESCRIPTOR;
    let address = (base + (RX_BUFFERS_AT + index * BUFFER) as u64) as u32 & RX_ADDRESS;
    let wrap = if index == RX_RING - 1 { RX_WRAP } else { 0 };
    memory.store32(at + 4, 0);
    memory.store32(at, address | wrap);
}

/// What its interrupt was for, which reading clears. Zero means it wasn't this controller's.
pub fn take_interrupt(regs: &mut impl Regs) -> u32 {
    regs.read(ISR)
}

#[cfg(test)]
mod tests;
