//! Intel's gigabit controllers on PCI: the 82540EM, which QEMU models as `e1000`, the 82574L, as `e1000e`,
//! and the 82576, as `igb`. Each has a ring of descriptors each way in memory, a head the controller moves
//! and a tail the driver does, and the same registers for most else. They differ in where queue 0's
//! registers are, in the shape of their descriptors, and in how EERD is laid out: the 82540EM's and the
//! 82574L's descriptors are the legacy ones, and the 82576 only has advanced ones in QEMU's model, so
//! that's what it gets. The 82574L and the 82576 have an IEEE 1588 clock as well, SYSTIM, and the 82576
//! a timestamp latched for one frame sent and one received at a time: see [`Systim`]. The 82540EM has
//! neither, nor MSI or MSI-X.
//!
//! A receive descriptor is the controller's from the tail on, and done when it says so. Each descriptor
//! has its own buffer of [`BUFFER`] bytes, big enough for any frame without jumbo frames, so a frame is
//! one descriptor: one that isn't, or that has an error, is thrown away. A transmit descriptor has its own
//! buffer too, and is free again once the controller says it's done with it, which it's asked to for every
//! one. Neither ring is ever full to the last descriptor, so that head and tail meeting only ever means
//! empty.

use super::{Counts, FrameError, MAX_FRAME, MIN_FRAME, StartError, usable_mac};
use crate::regs::Regs;
use crate::virtio::SharedMemory;

pub const INTEL: u16 = 0x8086;
/// The 82540EM, the 82574L, and the 82576.
pub const DEVICE_82540EM: u16 = 0x100e;
pub const DEVICE_82574L: u16 = 0x10d3;
pub const DEVICE_82576: u16 = 0x10c9;

pub const RX_RING: usize = 32;
pub const TX_RING: usize = 16;
const DESCRIPTOR: usize = 16;
pub const BUFFER: usize = 2048;

const RX_RING_AT: usize = 0;
const TX_RING_AT: usize = RX_RING_AT + RX_RING * DESCRIPTOR;
const RX_BUFFERS_AT: usize = (TX_RING_AT + TX_RING * DESCRIPTOR).next_multiple_of(128);
const TX_BUFFERS_AT: usize = RX_BUFFERS_AT + RX_RING * BUFFER;
/// How much shared memory one needs: both rings and a buffer for each descriptor.
pub const MEMORY: usize = TX_BUFFERS_AT + TX_RING * BUFFER;

// Registers, by their offsets in the first region. Those of queue 0 are where each part has them.
pub const CTRL: usize = 0x0000;
pub const STATUS: usize = 0x0008;
pub const EERD: usize = 0x0014;
pub const CTRL_EXT: usize = 0x0018;
pub const ICR: usize = 0x00c0;
pub const ITR: usize = 0x00c4;
pub const IMS: usize = 0x00d0;
pub const IMC: usize = 0x00d8;
/// The 82574L's map of interrupt causes to MSI-X vectors.
pub const IVAR: usize = 0x00e4;
pub const RCTL: usize = 0x0100;
pub const TCTL: usize = 0x0400;
pub const MTA: usize = 0x5200;
pub const RAL0: usize = 0x5400;
pub const RAH0: usize = 0x5404;
pub const ETQF0: usize = 0x5cb0;
pub const TSYNCRXCFG: usize = 0x5f50;
pub const SYSTIML: usize = 0xb600;
pub const SYSTIMH: usize = 0xb604;
pub const TIMINCA: usize = 0xb608;
pub const TSYNCTXCTL: usize = 0xb614;
pub const TXSTMPL: usize = 0xb618;
pub const TXSTMPH: usize = 0xb61c;
pub const TSYNCRXCTL: usize = 0xb620;
pub const RXSTMPL: usize = 0xb624;
pub const RXSTMPH: usize = 0xb628;
pub const RXSATRL: usize = 0xb62c;
pub const RXSATRH: usize = 0xb630;

/// Queue 0's registers, as offsets from where they start.
pub const DBAL: usize = 0x00;
pub const DBAH: usize = 0x04;
pub const DLEN: usize = 0x08;
pub const SRRCTL: usize = 0x0c;
pub const DH: usize = 0x10;
pub const DT: usize = 0x18;
pub const DCTL: usize = 0x28;

pub const CTRL_ASDE: u32 = 1 << 5;
pub const CTRL_SLU: u32 = 1 << 6;
pub const CTRL_RST: u32 = 1 << 26;
pub const STATUS_LU: u32 = 1 << 1;
pub const EERD_START: u32 = 1 << 0;
/// The 82574L's and 82576's EERD: done in bit 1, the word's address from bit 2.
pub const EERD_DONE: u32 = 1 << 1;
pub const EERD_ADDRESS_SHIFT: u32 = 2;
/// The 82540EM's: done in bit 4, the address from bit 8, as QEMU's `e1000` and Linux's `e1000` have it.
pub const EERD_DONE_82540: u32 = 1 << 4;
pub const EERD_ADDRESS_SHIFT_82540: u32 = 8;
pub const MDIC: usize = 0x0020;
pub const MDIC_REG_SHIFT: u32 = 16;
/// Its own PHY is always at address 1.
pub const MDIC_PHY: u32 = 1 << 21;
pub const MDIC_OP_WRITE: u32 = 1 << 26;
pub const MDIC_OP_READ: u32 = 1 << 27;
pub const MDIC_READY: u32 = 1 << 28;
pub const MDIC_ERROR: u32 = 1 << 30;
pub const PHY_CONTROL: u8 = 0;
pub const PHY_AUTONEGOTIATE: u16 = 1 << 12;
pub const PHY_RESTART_AUTONEGOTIATION: u16 = 1 << 9;
pub const RAH_AV: u32 = 1 << 31;
pub const RCTL_EN: u32 = 1 << 1;
pub const RCTL_MPE: u32 = 1 << 4;
pub const RCTL_BAM: u32 = 1 << 15;
pub const RCTL_SECRC: u32 = 1 << 26;
pub const TCTL_EN: u32 = 1 << 1;
pub const TCTL_PSP: u32 = 1 << 3;
pub const TCTL_CT: u32 = 0x0f << 4;
pub const TCTL_COLD: u32 = 0x3f << 12;
pub const DCTL_ENABLE: u32 = 1 << 25;
pub const SRRCTL_ONE_BUFFER: u32 = 0x0200_0000;

pub const ICR_TXDW: u32 = 1 << 0;
pub const ICR_LSC: u32 = 1 << 2;
pub const ICR_RXDMT0: u32 = 1 << 4;
pub const ICR_RXO: u32 = 1 << 6;
pub const ICR_RXT0: u32 = 1 << 7;
/// The 82574L's causes when it's interrupting by MSI-X.
pub const ICR_RXQ0: u32 = 1 << 20;
pub const ICR_TXQ0: u32 = 1 << 22;
pub const ICR_OTHER: u32 = 1 << 24;
/// What this asks to be interrupted for: a frame in, the ring running low or over, and the link. Not
/// frames sent, which nothing waits for.
pub const INTERRUPTS: u32 = ICR_LSC | ICR_RXDMT0 | ICR_RXO | ICR_RXT0;
/// The same, when they come by MSI-X on an 82574L, which has them go by its IVAR.
pub const INTERRUPTS_MSIX: u32 = INTERRUPTS | ICR_RXQ0 | ICR_OTHER;
/// Receive, transmit and everything else, each to vector 0 and valid.
pub const IVAR_ALL_TO_VECTOR_0: u32 = 0x8 | 0x8 << 8 | 0x8 << 16;

// Legacy descriptors, the 82574L's.
const LEGACY_LENGTH: usize = 8;
const LEGACY_RX_STATUS: usize = 12;
const LEGACY_TX_CMD: usize = 11;
const LEGACY_TX_STATUS: usize = 12;
const LEGACY_EOP: u8 = 1 << 0;
const LEGACY_IFCS: u8 = 1 << 1;
const LEGACY_RS: u8 = 1 << 3;
const STATUS_DD: u8 = 1 << 0;
const STATUS_EOP: u8 = 1 << 1;

// Advanced descriptors, the 82576's.
const ADV_RX_STATUS: usize = 8;
const ADV_RX_LENGTH: usize = 12;
const ADV_TX_CMD_TYPE_LEN: usize = 8;
const ADV_TX_OLINFO: usize = 12;
const ADV_DTYP_DATA: u32 = 0x0030_0000;
const ADV_DCMD_EOP: u32 = 1 << 24;
const ADV_DCMD_IFCS: u32 = 1 << 25;
const ADV_DCMD_RS: u32 = 1 << 27;
const ADV_DCMD_DEXT: u32 = 1 << 29;
pub const ADV_MAC_TSTAMP: u32 = 1 << 19;
const ADV_PAYLEN_SHIFT: u32 = 14;
const ADV_STAT_DD: u32 = 1 << 0;
const ADV_STAT_EOP: u32 = 1 << 1;
pub const ADV_STAT_TS: u32 = 1 << 16;
/// The errors that mean the frame's bad: CRC, symbol, sequence and RXE. Not those of checksums the controller
/// checked, which a fragment or a protocol it doesn't know can set, and the stack checks again anyway.
const ADV_ERRORS: u32 = 0x8700_0000;
const LEGACY_ERRORS: u8 = 0x87;

/// How many times to look for something the controller does by itself before giving up on it. It's a
/// count, as there's no clock here; under QEMU each look is a trip out of the guest.
pub const POLLS: u32 = 1_000_000;

/// Which part it is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Part {
    /// The 82540EM, `e1000`.
    I82540,
    /// The 82574L, `e1000e`.
    I82574,
    /// The 82576, `igb`.
    I82576,
}

impl Part {
    pub const fn device_id(self) -> u16 {
        match self {
            Self::I82540 => DEVICE_82540EM,
            Self::I82574 => DEVICE_82574L,
            Self::I82576 => DEVICE_82576,
        }
    }

    /// Where queue 0's receive registers start.
    pub const fn rx_queue(self) -> usize {
        match self {
            Self::I82540 | Self::I82574 => 0x2800,
            Self::I82576 => 0xc000,
        }
    }

    pub const fn tx_queue(self) -> usize {
        match self {
            Self::I82540 | Self::I82574 => 0x3800,
            Self::I82576 => 0xe000,
        }
    }

    /// Whether it has SYSTIM, the clock.
    pub const fn has_systim(self) -> bool {
        !matches!(self, Self::I82540)
    }

    /// Whether it has a clock with timestamps that this uses.
    pub const fn has_timestamps(self) -> bool {
        matches!(self, Self::I82576)
    }

    /// What EERD is to be written to read a word, and the bit that says it's read.
    pub const fn eerd(self, word: usize) -> (u32, u32) {
        match self {
            Self::I82540 => ((word as u32) << EERD_ADDRESS_SHIFT_82540 | EERD_START, EERD_DONE_82540),
            _ => ((word as u32) << EERD_ADDRESS_SHIFT | EERD_START, EERD_DONE),
        }
    }
}

/// How the controller's interrupt is to reach the CPU, which decides what it's asked for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum InterruptMode {
    /// By MSI-X, from vector 0 of its table.
    MsiX,
    /// By MSI.
    Msi,
    /// By its INTx pin, which may be shared.
    Intx,
    /// Not at all: everything's found by looking.
    None,
}

/// A controller, out of reset and running.
pub struct Intel<R, M> {
    regs: R,
    memory: M,
    part: Part,
    mac: [u8; 6],
    /// The next receive descriptor to look at.
    rx_next: usize,
    /// The next transmit descriptor to fill, and the oldest that might still be the controller's.
    tx_next: usize,
    tx_clean: usize,
    counts: Counts,
    /// Whether a frame sent has asked for a timestamp that hasn't been read.
    tx_stamp_pending: bool,
    /// Whether the descriptors coming are the rest of a frame in pieces, to be thrown away up to its end.
    in_pieces: bool,
}

/// A frame that has come in, and SYSTIM as the controller latched it on its arrival, if it did.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Received {
    pub length: usize,
    pub timestamp: Option<u64>,
}

/// Reads the MAC address QEMU, or a board's EEPROM, gave: from receive address 0 if it's been loaded,
/// as the controller does from its EEPROM at reset, or from words 0 to 2 of the EEPROM itself.
pub fn read_mac(regs: &mut impl Regs, part: Part) -> Option<[u8; 6]> {
    let rah = regs.read(RAH0);
    if rah & RAH_AV != 0 {
        let low = regs.read(RAL0).to_le_bytes();
        let high = rah.to_le_bytes();
        let mac = [low[0], low[1], low[2], low[3], high[0], high[1]];
        if usable_mac(mac) {
            return Some(mac);
        }
    }
    let mut mac = [0; 6];
    for word in 0..3 {
        let value = eeprom_word(regs, part, word)?.to_le_bytes();
        mac[2 * word] = value[0];
        mac[2 * word + 1] = value[1];
    }
    usable_mac(mac).then_some(mac)
}

/// One of its PHY's registers, by MDIC, if it answers.
pub fn phy_read(regs: &mut impl Regs, register: u8) -> Option<u16> {
    regs.write(MDIC, u32::from(register) << MDIC_REG_SHIFT | MDIC_PHY | MDIC_OP_READ);
    mdic_done(regs).map(|value| value as u16)
}

/// Writes one of its PHY's registers, by MDIC.
pub fn phy_write(regs: &mut impl Regs, register: u8, value: u16) -> Option<()> {
    regs.write(
        MDIC,
        u32::from(register) << MDIC_REG_SHIFT | MDIC_PHY | MDIC_OP_WRITE | u32::from(value),
    );
    mdic_done(regs).map(|_| ())
}

fn mdic_done(regs: &mut impl Regs) -> Option<u32> {
    for _ in 0..POLLS {
        let value = regs.read(MDIC);
        if value & MDIC_READY != 0 {
            return (value & MDIC_ERROR == 0).then_some(value);
        }
    }
    None
}

/// One word of the EEPROM, by EERD, if it answers, as the part lays EERD out.
pub fn eeprom_word(regs: &mut impl Regs, part: Part, word: usize) -> Option<u16> {
    let (request, done) = part.eerd(word);
    regs.write(EERD, request);
    for _ in 0..POLLS {
        let value = regs.read(EERD);
        if value & done != 0 {
            return Some((value >> 16) as u16);
        }
    }
    None
}

/// Which of the multicast table array's 4096 bits lets an address in, with RCTL's multicast offset at 0: the
/// address's bits 47 to 36, as Linux's `e1000_hash_mc_addr` and QEMU's `e1000x_rx_group_filter` have it.
pub fn mta_bit(mac: [u8; 6]) -> usize {
    (usize::from(mac[5]) << 4 | usize::from(mac[4] >> 4)) & 0xfff
}

impl<R: Regs, M: SharedMemory> Intel<R, M> {
    /// Resets it, finds its address, and sets up both rings with everything off but what's asked for.
    /// The link's up when the controller says, which on QEMU's 82576 is half a second after reset.
    pub fn start(mut regs: R, mut memory: M, part: Part, interrupts: InterruptMode) -> Result<Self, StartError> {
        if memory.size() < MEMORY || !memory.base().is_multiple_of(128) {
            return Err(StartError::BadMemory);
        }
        regs.write(IMC, u32::MAX);
        let control = regs.read(CTRL);
        regs.write(CTRL, control | CTRL_RST);
        // The reset bit clears itself once it's done, and nothing can be touched until then.
        let mut reset = false;
        for _ in 0..POLLS {
            if regs.read(CTRL) & CTRL_RST == 0 {
                reset = true;
                break;
            }
        }
        if !reset {
            return Err(StartError::NotResponding);
        }
        regs.write(IMC, u32::MAX);
        let _ = regs.read(ICR);
        let mac = read_mac(&mut regs, part).ok_or(StartError::NotResponding)?;
        // Its own address, which a reset may have left, and nothing else.
        let [a, b, c, d, e, f] = mac;
        regs.write(RAL0, u32::from_le_bytes([a, b, c, d]));
        regs.write(RAH0, u32::from_le_bytes([e, f, 0, 0]) | RAH_AV);
        for index in 0..128 {
            regs.write(MTA + 4 * index, 0);
        }
        let control = regs.read(CTRL);
        regs.write(CTRL, control | CTRL_SLU | CTRL_ASDE);
        // The 82576 comes out of a reset with its link down, and only autonegotiating brings it up again, as
        // Linux's igb asks its PHY to. The 82540EM and 82574L in QEMU's models keep their links.
        if regs.read(STATUS) & STATUS_LU == 0 {
            let control = phy_read(&mut regs, PHY_CONTROL).ok_or(StartError::NotResponding)?;
            let control = control | PHY_AUTONEGOTIATE | PHY_RESTART_AUTONEGOTIATION;
            phy_write(&mut regs, PHY_CONTROL, control).ok_or(StartError::NotResponding)?;
        }

        let base = memory.base();
        for index in 0..RX_RING {
            arm_rx(&mut memory, base, index);
        }
        for index in 0..TX_RING {
            memory.write(TX_RING_AT + index * DESCRIPTOR, &[0; DESCRIPTOR]);
        }
        memory.barrier();

        let rx = part.rx_queue();
        regs.write(rx + DCTL, 0);
        regs.write(rx + DBAL, (base + RX_RING_AT as u64) as u32);
        regs.write(rx + DBAH, ((base + RX_RING_AT as u64) >> 32) as u32);
        regs.write(rx + DLEN, (RX_RING * DESCRIPTOR) as u32);
        regs.write(rx + DH, 0);
        regs.write(rx + DT, 0);
        if part == Part::I82576 {
            regs.write(rx + SRRCTL, SRRCTL_ONE_BUFFER | (BUFFER / 1024) as u32);
            regs.write(rx + DCTL, DCTL_ENABLE);
        }
        let tx = part.tx_queue();
        regs.write(tx + DBAL, (base + TX_RING_AT as u64) as u32);
        regs.write(tx + DBAH, ((base + TX_RING_AT as u64) >> 32) as u32);
        regs.write(tx + DLEN, (TX_RING * DESCRIPTOR) as u32);
        regs.write(tx + DH, 0);
        regs.write(tx + DT, 0);
        if part == Part::I82576 {
            regs.write(tx + DCTL, DCTL_ENABLE);
        }
        regs.write(TCTL, TCTL_EN | TCTL_PSP | TCTL_CT | TCTL_COLD);
        // Multicast all goes up until the stack says which groups it's in, by `set_multicast`: PTP on a
        // device of its own never does.
        regs.write(RCTL, RCTL_EN | RCTL_BAM | RCTL_MPE | RCTL_SECRC);
        // All but one of the receive descriptors are the controller's.
        regs.write(rx + DT, (RX_RING - 1) as u32);

        regs.write(ITR, 0);
        match interrupts {
            InterruptMode::None => {}
            InterruptMode::MsiX if part == Part::I82574 => {
                regs.write(IVAR, IVAR_ALL_TO_VECTOR_0);
                regs.write(IMS, INTERRUPTS_MSIX);
            }
            _ => regs.write(IMS, INTERRUPTS),
        }
        Ok(Self {
            regs,
            memory,
            part,
            mac,
            rx_next: 0,
            tx_next: 0,
            tx_clean: 0,
            counts: Counts::default(),
            tx_stamp_pending: false,
            in_pieces: false,
        })
    }

    pub fn mac(&self) -> [u8; 6] {
        self.mac
    }

    pub fn part(&self) -> Part {
        self.part
    }

    pub fn counts(&self) -> Counts {
        self.counts
    }

    pub fn link_up(&mut self) -> bool {
        self.regs.read(STATUS) & STATUS_LU != 0
    }

    /// What it's interrupting for, which reading clears. An interrupt handler calls this, through its own
    /// registers, with [`take_interrupt`].
    pub fn regs(&mut self) -> &mut R {
        &mut self.regs
    }

    /// Lets in frames to these multicast addresses, by the multicast table array, and others that hash the
    /// same, or with none given, every multicast frame.
    pub fn set_multicast(&mut self, groups: Option<&[[u8; 6]]>) {
        let mut table = [0u32; 128];
        for &mac in groups.unwrap_or(&[]) {
            let bit = mta_bit(mac);
            table[bit >> 5] |= 1 << (bit & 31);
        }
        for (index, word) in table.iter().enumerate() {
            self.regs.write(MTA + 4 * index, *word);
        }
        let control = self.regs.read(RCTL) & !RCTL_MPE;
        self.regs
            .write(RCTL, if groups.is_some() { control } else { control | RCTL_MPE });
    }

    /// Takes back every transmit descriptor that's done, oldest first, as the controller does them in order.
    fn reclaim(&mut self) {
        while self.tx_clean != self.tx_next {
            let at = TX_RING_AT + self.tx_clean * DESCRIPTOR;
            let done = match self.part {
                Part::I82540 | Part::I82574 => self.memory.load32(at + LEGACY_TX_STATUS) & u32::from(STATUS_DD) != 0,
                Part::I82576 => self.memory.load32(at + ADV_TX_OLINFO) & ADV_STAT_DD != 0,
            };
            if !done {
                break;
            }
            self.tx_clean = (self.tx_clean + 1) % TX_RING;
        }
    }

    /// Hands over a frame to go, and doesn't wait for it to.
    pub fn send(&mut self, frame: &[u8]) -> Result<(), FrameError> {
        self.queue(frame, false)
    }

    fn queue(&mut self, frame: &[u8], stamp: bool) -> Result<(), FrameError> {
        if !(MIN_FRAME..=MAX_FRAME).contains(&frame.len()) {
            return Err(FrameError::BadLength);
        }
        self.reclaim();
        let next = (self.tx_next + 1) % TX_RING;
        if next == self.tx_clean {
            return Err(FrameError::Full);
        }
        let buffer = TX_BUFFERS_AT + self.tx_next * BUFFER;
        self.memory.write(buffer, frame);
        let address = self.memory.base() + buffer as u64;
        let at = TX_RING_AT + self.tx_next * DESCRIPTOR;
        let mut descriptor = [0; DESCRIPTOR];
        descriptor[..8].copy_from_slice(&address.to_le_bytes());
        match self.part {
            Part::I82540 | Part::I82574 => {
                descriptor[LEGACY_LENGTH..LEGACY_LENGTH + 2].copy_from_slice(&(frame.len() as u16).to_le_bytes());
                descriptor[LEGACY_TX_CMD] = LEGACY_EOP | LEGACY_IFCS | LEGACY_RS;
            }
            Part::I82576 => {
                let mut command =
                    frame.len() as u32 | ADV_DTYP_DATA | ADV_DCMD_DEXT | ADV_DCMD_EOP | ADV_DCMD_IFCS | ADV_DCMD_RS;
                if stamp {
                    command |= ADV_MAC_TSTAMP;
                }
                descriptor[ADV_TX_CMD_TYPE_LEN..ADV_TX_CMD_TYPE_LEN + 4].copy_from_slice(&command.to_le_bytes());
                let olinfo = (frame.len() as u32) << ADV_PAYLEN_SHIFT;
                descriptor[ADV_TX_OLINFO..ADV_TX_OLINFO + 4].copy_from_slice(&olinfo.to_le_bytes());
            }
        }
        self.memory.write(at, &descriptor);
        // The descriptor and its buffer are in memory before the controller's told to look.
        self.memory.barrier();
        self.tx_next = next;
        self.regs.write(self.part.tx_queue() + DT, next as u32);
        self.counts.sent += 1;
        Ok(())
    }

    /// Sends a frame and has the controller latch SYSTIM as it goes, which [`take_tx_stamp`] reads. Only
    /// one can be latched at a time: one still there from before is thrown away first. Only the 82576
    /// does this.
    ///
    /// [`take_tx_stamp`]: Self::take_tx_stamp
    pub fn send_stamped(&mut self, frame: &[u8]) -> Result<(), FrameError> {
        if !self.part.has_timestamps() {
            return self.send(frame);
        }
        if self.regs.read(TSYNCTXCTL) & TSYNC_VALID != 0 {
            let _ = self.regs.read(TXSTMPL);
            let _ = self.regs.read(TXSTMPH);
        }
        self.queue(frame, true)?;
        self.tx_stamp_pending = true;
        Ok(())
    }

    /// The SYSTIM latched for the last frame sent by [`send_stamped`], once it's there. It's looked for
    /// so many times, as it's latched when the frame goes, which needn't be at once.
    ///
    /// [`send_stamped`]: Self::send_stamped
    pub fn take_tx_stamp(&mut self, polls: u32) -> Option<u64> {
        if !self.tx_stamp_pending {
            return None;
        }
        for _ in 0..polls.max(1) {
            if self.regs.read(TSYNCTXCTL) & TSYNC_VALID != 0 {
                self.tx_stamp_pending = false;
                // Low first: reading the high half lets it latch the next.
                let low = self.regs.read(TXSTMPL);
                let high = self.regs.read(TXSTMPH);
                return Some(u64::from(high) << 32 | u64::from(low));
            }
        }
        None
    }

    /// Takes a frame that has come, if there is one, and gives its descriptor back. It doesn't wait.
    pub fn receive(&mut self, buffer: &mut [u8]) -> Result<Option<Received>, FrameError> {
        loop {
            let at = RX_RING_AT + self.rx_next * DESCRIPTOR;
            let (done, whole, bad, length, stamped) = match self.part {
                Part::I82540 | Part::I82574 => {
                    let word = self.memory.load32(at + LEGACY_RX_STATUS);
                    let status = word as u8;
                    let errors = (word >> 8) as u8;
                    let length = usize::from(self.memory.load16(at + LEGACY_LENGTH));
                    (
                        status & STATUS_DD != 0,
                        status & STATUS_EOP != 0,
                        errors & LEGACY_ERRORS != 0,
                        length,
                        false,
                    )
                }
                Part::I82576 => {
                    let status = self.memory.load32(at + ADV_RX_STATUS);
                    let length = usize::from(self.memory.load16(at + ADV_RX_LENGTH));
                    (
                        status & ADV_STAT_DD != 0,
                        status & ADV_STAT_EOP != 0,
                        status & ADV_ERRORS != 0,
                        length,
                        status & ADV_STAT_TS != 0,
                    )
                }
            };
            if !done {
                return Ok(None);
            }
            // The rest of the descriptor is read only after it's seen to be done.
            self.memory.barrier();
            let timestamp = if stamped { Some(self.take_rx_stamp()) } else { None };
            let index = self.rx_next;
            let rest_of_pieces = core::mem::replace(&mut self.in_pieces, !whole);
            let result = if rest_of_pieces || !whole || bad || !(MIN_FRAME..=BUFFER).contains(&length) {
                self.counts.dropped += 1;
                None
            } else if length > buffer.len() {
                self.counts.dropped += 1;
                Some(Err(FrameError::TooSmall))
            } else {
                self.memory.read(RX_BUFFERS_AT + index * BUFFER, &mut buffer[..length]);
                self.counts.received += 1;
                Some(Ok(Some(Received { length, timestamp })))
            };
            let base = self.memory.base();
            arm_rx(&mut self.memory, base, index);
            self.memory.barrier();
            self.rx_next = (index + 1) % RX_RING;
            // This one's the controller's again: the tail is always one short of the next to look at.
            self.regs.write(self.part.rx_queue() + DT, index as u32);
            if let Some(result) = result {
                return result;
            }
        }
    }

    /// Reads what the controller latched for a frame it says it timestamped, which lets it latch another.
    /// The descriptor's bit says which frame it was. RXSATRL and RXSATRH are meant to say too, by the
    /// message's source and sequence ID, but QEMU's model reads them through a C struct with padding in it,
    /// so they hold other bytes of the header: they're read only because reading RXSATRH is what unlatches.
    fn take_rx_stamp(&mut self) -> u64 {
        let low = self.regs.read(RXSTMPL);
        let high = self.regs.read(RXSTMPH);
        let _ = self.regs.read(RXSATRL);
        let _ = self.regs.read(RXSATRH);
        u64::from(high) << 32 | u64::from(low)
    }

    /// Turns on the 82576's timestamps: for every frame sent with [`send_stamped`], and for frames received
    /// with this EtherType whose first byte of PTP header is `first_byte`, its transportSpecific and
    /// messageType. QEMU's model only latches PTP on Ethernet that way, never in UDP, and only one kind of
    /// message, so that's all that's asked for.
    ///
    /// [`send_stamped`]: Self::send_stamped
    pub fn enable_timestamps(&mut self, ether_type: u16, first_byte: u8) {
        if !self.part.has_timestamps() {
            return;
        }
        self.regs.write(TSYNCTXCTL, TSYNC_ENABLED);
        self.regs
            .write(ETQF0, u32::from(ether_type) | ETQF_FILTER_ENABLE | ETQF_1588);
        self.regs.write(TSYNCRXCFG, u32::from(first_byte) << 8);
        self.regs.write(TSYNCRXCTL, TSYNC_ENABLED | TSYNCRXCTL_L2_V2);
        // Anything left latched from before would stop the next being.
        let _ = self.regs.read(RXSATRH);
        let _ = self.regs.read(TXSTMPH);
    }

    /// Which kind of PTP message frames are timestamped on arrival, by the first byte of their header.
    pub fn set_rx_stamp_kind(&mut self, first_byte: u8) {
        self.regs.write(TSYNCRXCFG, u32::from(first_byte) << 8);
    }
}

pub const TSYNC_VALID: u32 = 1 << 0;
pub const TSYNC_ENABLED: u32 = 1 << 4;
pub const TSYNCRXCTL_L2_V2: u32 = 0;
pub const ETQF_FILTER_ENABLE: u32 = 1 << 26;
pub const ETQF_1588: u32 = 1 << 30;

/// Gives a receive descriptor and its buffer to the controller, with nothing done in it.
fn arm_rx(memory: &mut impl SharedMemory, base: u64, index: usize) {
    let at = RX_RING_AT + index * DESCRIPTOR;
    let address = base + (RX_BUFFERS_AT + index * BUFFER) as u64;
    let mut descriptor = [0; DESCRIPTOR];
    descriptor[..8].copy_from_slice(&address.to_le_bytes());
    // In both shapes, what's after the address is where it writes back; for the 82576 it's the header
    // buffer's address, none, as there's no splitting.
    memory.write(at, &descriptor);
}

/// What an interrupt was for, of the causes asked for in IMS, and so whether it was this controller's at all:
/// reading ICR clears it, and on a shared INTx line it's all that says. A cause not asked for, such as TXDW after
/// every frame sent, is in ICR without having interrupted anyone, and isn't this controller's interrupt. An
/// 82574L by MSI-X sets bits of its own as well, which IMS has too.
pub fn take_interrupt(regs: &mut impl Regs) -> u32 {
    let causes = regs.read(ICR);
    causes & regs.read(IMS)
}

/// Whether causes read from ICR mean there might be frames to take.
pub const fn means_receive(causes: u32) -> bool {
    causes & (ICR_RXT0 | ICR_RXDMT0 | ICR_RXO | ICR_RXQ0) != 0
}

/// The 82576's SYSTIM, as a clock. TIMINCA adds `INCVALUE` every 16 ns, or every `INCPERIOD` times that:
/// with Linux's settings for the part, which these are, it counts 2^-19 nanoseconds, so it wraps every
/// 2^45 ns, which is 9.8 hours, and its rate can be set in steps of 2^-23, 0.12 parts per million. That's
/// what the rate is in hardware; the time is set and stepped here, as an offset added to it, as Linux does
/// with its timecounter for this part. QEMU's model ignores writes to SYSTIM in any case, as each read
/// works it out from its own virtual clock.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Systim {
    /// The last raw value read, which what's read next is taken as near.
    last: u64,
    /// How many times it's wrapped before `last`.
    wraps: i64,
    /// Added to its nanoseconds to give the time.
    offset: i64,
    /// The rate asked for, in scaled parts per million: 2^-16 ppm.
    scaled_ppm: i64,
    /// Taken off its nanoseconds, so that they don't jump where QEMU's model jumps: see [`Self::take_out_jump`].
    correction: i64,
}

/// SYSTIM's fraction of a nanosecond, in bits.
pub const SYSTIM_SHIFT: u32 = 19;
/// TIMINCA for 1 ns a nanosecond: an INCPERIOD of 1 and an INCVALUE of 16 × 2^19.
pub const INCVALUE_NOMINAL: u32 = 16 << SYSTIM_SHIFT;
pub const TIMINCA_NOMINAL: u32 = 1 << 24 | INCVALUE_NOMINAL;
/// One part per million in scaled parts per million, as Zephyr's `PTP_CLOCK_SCALED_PPM_ONE`.
pub const SCALED_PPM_ONE: i64 = 1 << 16;
/// The furthest the rate can be moved, in scaled parts per million: 1000 ppm either way.
pub const MAX_SCALED_PPM: i64 = 1000 * SCALED_PPM_ONE;
const HALF_WRAP: u64 = 1 << 63;

impl Systim {
    pub const fn new() -> Self {
        Self {
            last: 0,
            wraps: 0,
            offset: 0,
            scaled_ppm: 0,
            correction: 0,
        }
    }

    /// The nanoseconds a raw value is, taken as the one nearest the last read, so that a timestamp latched
    /// a little before a wrap is still before it.
    pub fn nanos_near(&self, raw: u64) -> i64 {
        let wraps = if raw > self.last && raw - self.last > HALF_WRAP {
            self.wraps - 1
        } else if raw < self.last && self.last - raw > HALF_WRAP {
            self.wraps + 1
        } else {
            self.wraps
        };
        (wraps << (64 - SYSTIM_SHIFT))
            .wrapping_add((raw >> SYSTIM_SHIFT) as i64)
            .wrapping_sub(self.correction)
    }

    /// Takes a fresh read of SYSTIM, and gives its nanoseconds, counting each wrap since the last.
    pub fn read(&mut self, raw: u64) -> i64 {
        let nanos = self.nanos_near(raw);
        if raw < self.last && self.last - raw > HALF_WRAP {
            self.wraps += 1;
        } else if raw > self.last && raw - self.last > HALF_WRAP {
            self.wraps -= 1;
        }
        self.last = raw;
        nanos
    }

    /// The time at some nanoseconds of SYSTIM's.
    pub fn time(&self, nanos: i64) -> i64 {
        nanos.saturating_add(self.offset)
    }

    /// Makes the time `time` at SYSTIM's `nanos`.
    pub fn set(&mut self, nanos: i64, time: i64) {
        self.offset = time.saturating_sub(nanos);
    }

    /// Steps the time.
    pub fn step(&mut self, by: i64) {
        self.offset = self.offset.saturating_add(by);
    }

    pub fn scaled_ppm(&self) -> i64 {
        self.scaled_ppm
    }

    /// What TIMINCA is to be for a rate this much faster, in scaled parts per million, or `None` past
    /// [`MAX_SCALED_PPM`]. It's rounded to the nearest of what INCVALUE can be.
    pub fn timinca(scaled_ppm: i64) -> Option<u32> {
        if !(-MAX_SCALED_PPM..=MAX_SCALED_PPM).contains(&scaled_ppm) {
            return None;
        }
        // INCVALUE × (1 + scaled_ppm / (10^6 × 2^16)), rounded half away from zero.
        let denominator = 1_000_000i128 * i128::from(SCALED_PPM_ONE);
        let numerator = i128::from(INCVALUE_NOMINAL) * i128::from(scaled_ppm);
        let half = denominator / 2;
        let delta = if numerator >= 0 {
            (numerator + half) / denominator
        } else {
            (numerator - half) / denominator
        };
        Some(1 << 24 | (i128::from(INCVALUE_NOMINAL) + delta) as u32)
    }

    /// QEMU's model moves SYSTIM when TIMINCA's written, by twice the change in rate times all of its
    /// virtual time so far, the wrong way: its `e1000x_set_timinca` adds to its offset what it ought to
    /// take away. Given the nanoseconds of three reads, one just before the write, one just after and one
    /// more after that, this takes the jump out of the counter itself, as near as the spacing of the reads can
    /// say how long the first two were apart: what PTP measures with is the counter, which mustn't jump. A
    /// timestamp latched before the write and read after it is out by the jump, which a frame has to arrive in
    /// the few microseconds between the servo and the write to be. Real parts don't jump, and nothing calls
    /// this for them.
    pub fn take_out_jump(&mut self, before: i64, after: i64, again: i64) {
        let jump = (after - before) - (again - after);
        self.correction = self.correction.wrapping_add(jump);
    }

    /// Records the rate that's been set.
    pub fn set_scaled_ppm(&mut self, scaled_ppm: i64) {
        self.scaled_ppm = scaled_ppm;
    }
}

impl Default for Systim {
    fn default() -> Self {
        Self::new()
    }
}

/// Parts per billion as scaled parts per million, rounded to the nearest, as Zephyr's
/// `ptp_clock_scaled_ppm_to_ppb` is the other way round.
pub fn ppb_to_scaled_ppm(ppb: f64) -> i64 {
    let scaled = ppb * (SCALED_PPM_ONE as f64) / 1000.0;
    if scaled >= 0.0 {
        (scaled + 0.5) as i64
    } else {
        (scaled - 0.5) as i64
    }
}

/// Scaled parts per million as parts per billion, rounded to the nearest: Zephyr's
/// `ptp_clock_scaled_ppm_to_ppb`, which rounds half away from zero.
pub fn scaled_ppm_to_ppb(scaled_ppm: i64) -> i64 {
    let remainder = (scaled_ppm % 8192) * 125;
    (scaled_ppm / 8192) * 125 + (remainder + if remainder < 0 { -4096 } else { 4096 }) / 8192
}

/// A ratio of frequencies, as Zephyr's older `ptp_clock_rate_adjust` takes, as scaled parts per million.
pub fn ratio_to_scaled_ppm(ratio: f64) -> i64 {
    ppb_to_scaled_ppm((ratio - 1.0) * 1e9)
}

#[cfg(test)]
mod tests;
