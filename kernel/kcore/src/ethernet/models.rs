//! Models of the controllers, for tests, which know only what they're told through registers and what they
//! read in memory, as the parts do, and which can be told to misbehave.

use crate::regs::Regs;
use crate::virtio::SharedMemory;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use std::vec;
use std::vec::Vec;

/// Bytes as memory a controller shares, at some address, which counts barriers.
pub struct Bytes {
    pub base: u64,
    pub bytes: Vec<u8>,
    pub barriers: Cell<u32>,
}

impl Bytes {
    pub fn new(base: u64, size: usize) -> Self {
        Self {
            base,
            bytes: vec![0; size],
            barriers: Cell::new(0),
        }
    }

    pub fn offset(&self, address: u64) -> usize {
        let offset = address.checked_sub(self.base).expect("below the shared memory") as usize;
        assert!(offset <= self.bytes.len(), "{address:#x} past the shared memory");
        offset
    }

    pub fn slice(&self, address: u64, length: usize) -> &[u8] {
        let at = self.offset(address);
        &self.bytes[at..at + length]
    }

    pub fn slice_mut(&mut self, address: u64, length: usize) -> &mut [u8] {
        let at = self.offset(address);
        &mut self.bytes[at..at + length]
    }

    pub fn u32_at(&self, address: u64) -> u32 {
        u32::from_le_bytes(self.slice(address, 4).try_into().unwrap())
    }

    pub fn u64_at(&self, address: u64) -> u64 {
        u64::from_le_bytes(self.slice(address, 8).try_into().unwrap())
    }

    pub fn put_u32(&mut self, address: u64, value: u32) {
        self.slice_mut(address, 4).copy_from_slice(&value.to_le_bytes());
    }
}

/// A handle on memory that a model shares with whatever's driving it.
pub struct SharedBytes<T>(pub Rc<RefCell<T>>, pub fn(&T) -> &Bytes, pub fn(&mut T) -> &mut Bytes);

impl<T> SharedMemory for SharedBytes<T> {
    fn base(&self) -> u64 {
        (self.1)(&self.0.borrow()).base
    }

    fn size(&self) -> usize {
        (self.1)(&self.0.borrow()).bytes.len()
    }

    fn load16(&self, offset: usize) -> u16 {
        let model = self.0.borrow();
        let bytes = &(self.1)(&model).bytes;
        u16::from_le_bytes(bytes[offset..offset + 2].try_into().unwrap())
    }

    fn load32(&self, offset: usize) -> u32 {
        let model = self.0.borrow();
        let bytes = &(self.1)(&model).bytes;
        u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
    }

    fn store16(&mut self, offset: usize, value: u16) {
        let mut model = self.0.borrow_mut();
        (self.2)(&mut model).bytes[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
    }

    fn store32(&mut self, offset: usize, value: u32) {
        let mut model = self.0.borrow_mut();
        (self.2)(&mut model).bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }

    fn read(&self, offset: usize, out: &mut [u8]) {
        let model = self.0.borrow();
        out.copy_from_slice(&(self.1)(&model).bytes[offset..offset + out.len()]);
    }

    fn write(&mut self, offset: usize, data: &[u8]) {
        let mut model = self.0.borrow_mut();
        (self.2)(&mut model).bytes[offset..offset + data.len()].copy_from_slice(data);
    }

    fn barrier(&self) {
        let model = self.0.borrow();
        let bytes = (self.1)(&model);
        bytes.barriers.set(bytes.barriers.get() + 1);
    }
}

pub mod intel {
    use super::*;
    use crate::ethernet::intel::*;

    /// What's on the far end: frames it's been sent, and how it misbehaves.
    pub struct Nic {
        pub part: Part,
        pub regs: HashMap<usize, u32>,
        pub memory: Bytes,
        pub eeprom: [u16; 64],
        /// What it's sent, in order.
        pub sent: Vec<Vec<u8>>,
        /// The commands each sent frame's descriptor had.
        pub commands: Vec<u32>,
        /// Reads of CTRL that still show reset in progress, after it's asked for.
        pub reset_reads: u32,
        pub resets: u32,
        /// Whether it never comes out of reset.
        pub stuck_in_reset: bool,
        /// Whether reset leaves receive address 0 empty, so that the address must come from the EEPROM.
        pub empty_ral: bool,
        /// How many transmit descriptors it leaves undone before getting round to them.
        pub tx_lag: usize,
        pending_tx: VecDeque<usize>,
        /// Its virtual clock, in nanoseconds, that SYSTIM is worked out from, as QEMU's is.
        pub now: u64,
        timadj: i64,
        pub rx_stamps: u32,
        pub tx_stamps: u32,
        pub phy: [u16; 32],
        /// Reads of STATUS until autonegotiation's done, once it's been started.
        pub autonegotiating: Option<u32>,
        /// Whether its PHY never answers on MDIC.
        pub phy_dead: bool,
    }

    pub const BASE: u64 = 0x4000_0000;

    impl Nic {
        pub fn new(part: Part, mac: [u8; 6]) -> Rc<RefCell<Self>> {
            let mut eeprom = [0u16; 64];
            for word in 0..3 {
                eeprom[word] = u16::from_le_bytes([mac[2 * word], mac[2 * word + 1]]);
            }
            let mut nic = Self {
                part,
                regs: HashMap::new(),
                memory: Bytes::new(BASE, MEMORY),
                eeprom,
                sent: Vec::new(),
                commands: Vec::new(),
                reset_reads: 3,
                resets: 0,
                stuck_in_reset: false,
                empty_ral: false,
                tx_lag: 0,
                pending_tx: VecDeque::new(),
                now: 0,
                timadj: 0,
                rx_stamps: 0,
                tx_stamps: 0,
                phy: [0; 32],
                autonegotiating: None,
                phy_dead: false,
            };
            nic.reset();
            Rc::new(RefCell::new(nic))
        }

        fn reset(&mut self) {
            self.regs.clear();
            // As QEMU's models: the 82540EM and 82574L keep their links through a reset, and the 82576 loses it.
            if self.part != Part::I82576 {
                self.regs.insert(STATUS, STATUS_LU);
            }
            self.phy = [0; 32];
            self.phy[0] = 0x1140;
            self.autonegotiating = None;
            if !self.empty_ral {
                let [a, b, c, d, e, f] = self.mac();
                self.regs.insert(RAL0, u32::from_le_bytes([a, b, c, d]));
                self.regs.insert(RAH0, u32::from_le_bytes([e, f, 0, 0]) | RAH_AV);
            }
            if self.part == Part::I82576 {
                // Queue 0 starts enabled, as the part's does.
                self.regs.insert(self.part.rx_queue() + DCTL, DCTL_ENABLE);
                self.regs.insert(self.part.tx_queue() + DCTL, DCTL_ENABLE);
            }
            self.pending_tx.clear();
        }

        pub fn mac(&self) -> [u8; 6] {
            let mut mac = [0; 6];
            for word in 0..3 {
                mac[2 * word..2 * word + 2].copy_from_slice(&self.eeprom[word].to_le_bytes());
            }
            mac
        }

        pub fn reg(&self, offset: usize) -> u32 {
            self.regs.get(&offset).copied().unwrap_or(0)
        }

        fn systim(&self) -> u64 {
            let timinca = self.reg(TIMINCA);
            let incvalue = u128::from(timinca & 0xff_ffff);
            let incperiod = u128::from((timinca >> 24).max(1));
            (i128::from(self.timadj) + (u128::from(self.now) * incvalue / (incperiod * 16)) as i128) as u64
        }

        fn set_timinca(&mut self, value: u32) {
            // As QEMU's e1000x_set_timinca: SYSTIM carries on from where it is.
            let old = self.reg(TIMINCA);
            let ns = i128::from(self.now);
            let part = |v: u32| ns * i128::from(v & 0xff_ffff) / i128::from((v >> 24).max(1));
            self.timadj += ((part(value) - part(old)) / 16) as i64;
            self.regs.insert(TIMINCA, value);
        }

        pub fn read(&mut self, offset: usize) -> u32 {
            match offset {
                CTRL => {
                    let value = self.reg(CTRL);
                    if value & CTRL_RST != 0 && !self.stuck_in_reset {
                        if self.reset_reads == 0 {
                            self.reset();
                            self.resets += 1;
                            self.reset_reads = 3;
                            return self.reg(CTRL);
                        }
                        self.reset_reads -= 1;
                    }
                    value
                }
                ICR => self.regs.insert(ICR, 0).unwrap_or(0),
                STATUS => {
                    if let Some(left) = self.autonegotiating {
                        if left == 0 {
                            self.autonegotiating = None;
                            self.regs.insert(STATUS, self.reg(STATUS) | STATUS_LU);
                        } else {
                            self.autonegotiating = Some(left - 1);
                        }
                    }
                    self.reg(STATUS)
                }
                SYSTIML => {
                    let systim = self.systim();
                    self.regs.insert(SYSTIMH, (systim >> 32) as u32);
                    systim as u32
                }
                TXSTMPH => {
                    let value = self.reg(TXSTMPH);
                    self.regs.insert(TSYNCTXCTL, self.reg(TSYNCTXCTL) & !TSYNC_VALID);
                    value
                }
                RXSATRH => {
                    let value = self.reg(RXSATRH);
                    self.regs.insert(TSYNCRXCTL, self.reg(TSYNCRXCTL) & !TSYNC_VALID);
                    value
                }
                _ => self.reg(offset),
            }
        }

        pub fn write(&mut self, offset: usize, value: u32) {
            let tx_tail = self.part.tx_queue() + DT;
            match offset {
                EERD => {
                    // Each part's own layout, the 82540EM's as QEMU's `flash_eerd_read`.
                    let (shift, done, mask) = match self.part {
                        Part::I82540 => (EERD_ADDRESS_SHIFT_82540, EERD_DONE_82540, 0xff),
                        _ => (EERD_ADDRESS_SHIFT, EERD_DONE, 0x3fff),
                    };
                    let word = (value >> shift) as usize & mask;
                    if value & EERD_START != 0 && word < self.eeprom.len() {
                        self.regs
                            .insert(EERD, u32::from(self.eeprom[word]) << 16 | (word as u32) << shift | done);
                    } else {
                        self.regs.insert(EERD, 0);
                    }
                }
                IMC => {
                    self.regs.insert(IMS, self.reg(IMS) & !value);
                }
                IMS => {
                    self.regs.insert(IMS, self.reg(IMS) | value);
                }
                TIMINCA => self.set_timinca(value),
                MDIC => {
                    let register = (value >> MDIC_REG_SHIFT & 31) as usize;
                    let result = if self.phy_dead {
                        0
                    } else if value >> 21 & 31 != 1 {
                        value | MDIC_ERROR | MDIC_READY
                    } else if value & MDIC_OP_READ != 0 {
                        value & !0xffff | u32::from(self.phy[register]) | MDIC_READY
                    } else {
                        let data = value as u16;
                        self.phy[register] = data & !PHY_RESTART_AUTONEGOTIATION;
                        if register == 0 && data & PHY_RESTART_AUTONEGOTIATION != 0 && data & PHY_AUTONEGOTIATE != 0 {
                            self.regs.insert(STATUS, self.reg(STATUS) & !STATUS_LU);
                            self.autonegotiating = Some(5);
                        }
                        value | MDIC_READY
                    };
                    self.regs.insert(MDIC, result);
                }
                // Bits the controller owns keep what it says.
                TSYNCTXCTL | TSYNCRXCTL => {
                    self.regs
                        .insert(offset, value & !TSYNC_VALID | self.reg(offset) & TSYNC_VALID);
                }
                _ if offset == tx_tail => {
                    self.regs.insert(offset, value);
                    self.transmit();
                }
                _ => {
                    self.regs.insert(offset, value);
                }
            }
        }

        fn ring(&self, queue: usize) -> (u64, usize) {
            let base = u64::from(self.reg(queue + DBAL)) | u64::from(self.reg(queue + DBAH)) << 32;
            (base, self.reg(queue + DLEN) as usize / 16)
        }

        fn transmit(&mut self) {
            let queue = self.part.tx_queue();
            if self.reg(TCTL) & TCTL_EN == 0 || self.part == Part::I82576 && self.reg(queue + DCTL) & DCTL_ENABLE == 0 {
                return;
            }
            let (base, count) = self.ring(queue);
            let tail = self.reg(queue + DT) as usize;
            let mut head = self.reg(queue + DH) as usize;
            while head != tail {
                self.pending_tx.push_back(head);
                head = (head + 1) % count;
            }
            self.regs.insert(queue + DH, head as u32);
            while self.pending_tx.len() > self.tx_lag {
                let index = self.pending_tx.pop_front().unwrap();
                self.send_one(base + 16 * index as u64);
            }
        }

        /// Does every transmit descriptor it's been lagging behind on.
        pub fn catch_up(&mut self) {
            let (base, _) = self.ring(self.part.tx_queue());
            while let Some(index) = self.pending_tx.pop_front() {
                self.send_one(base + 16 * index as u64);
            }
        }

        fn send_one(&mut self, descriptor: u64) {
            let address = self.memory.u64_at(descriptor);
            let (length, command) = match self.part {
                Part::I82540 | Part::I82574 => {
                    let word = self.memory.u32_at(descriptor + 8);
                    ((word & 0xffff) as usize, word)
                }
                Part::I82576 => {
                    let word = self.memory.u32_at(descriptor + 8);
                    assert_eq!(word & 0x2030_0000, 0x2030_0000, "not an advanced data descriptor");
                    ((word & 0xffff) as usize, word)
                }
            };
            let frame = self.memory.slice(address, length).to_vec();
            if self.part == Part::I82576
                && command & ADV_MAC_TSTAMP != 0
                && self.reg(TSYNCTXCTL) & TSYNC_ENABLED != 0
                && self.reg(TSYNCTXCTL) & TSYNC_VALID == 0
            {
                let systim = self.systim();
                self.regs.insert(TXSTMPL, systim as u32);
                self.regs.insert(TXSTMPH, (systim >> 32) as u32);
                self.regs.insert(TSYNCTXCTL, self.reg(TSYNCTXCTL) | TSYNC_VALID);
                self.tx_stamps += 1;
            }
            self.sent.push(frame);
            self.commands.push(command);
            match self.part {
                Part::I82540 | Part::I82574 => {
                    let word = self.memory.u32_at(descriptor + 12);
                    self.memory.put_u32(descriptor + 12, word | 1);
                }
                Part::I82576 => self.memory.put_u32(descriptor + 12, 1),
            }
            self.raise(ICR_TXDW);
        }

        fn raise(&mut self, cause: u32) {
            self.regs.insert(ICR, self.reg(ICR) | cause);
        }

        /// Whether it'd interrupt now.
        pub fn interrupting(&self) -> bool {
            self.reg(ICR) & self.reg(IMS) != 0
        }

        /// A frame arriving, written as the part would. `pieces` splits it over that many descriptors, with
        /// only the last saying it's the end; `errors` are put in the first's error bits. Returns whether
        /// it was taken in.
        pub fn deliver_with(&mut self, frame: &[u8], pieces: usize, errors: u32) -> bool {
            let queue = self.part.rx_queue();
            if self.reg(RCTL) & RCTL_EN == 0 || self.reg(STATUS) & STATUS_LU == 0 {
                return false;
            }
            let (base, count) = self.ring(queue);
            let tail = self.reg(queue + DT) as usize;
            let mut head = self.reg(queue + DH) as usize;
            // Room for every piece, or it's not taken.
            let free = (tail + count - head) % count;
            if free < pieces {
                self.raise(ICR_RXO);
                return false;
            }
            let stamped = self.stamps(frame);
            let chunk = frame.len().div_ceil(pieces);
            for (index, piece) in frame.chunks(chunk.max(1)).enumerate() {
                let last = index + 1 == pieces;
                let descriptor = base + 16 * head as u64;
                let address = self.memory.u64_at(descriptor);
                self.memory.slice_mut(address, piece.len()).copy_from_slice(piece);
                match self.part {
                    Part::I82540 | Part::I82574 => {
                        let status = 1 | if last { 2 } else { 0 };
                        let errors = if index == 0 { errors & 0xff } else { 0 };
                        self.memory.put_u32(descriptor + 8, piece.len() as u32);
                        self.memory.put_u32(descriptor + 12, status | errors << 8);
                    }
                    Part::I82576 => {
                        let mut status = 1 | if last { 2 } else { 0 };
                        if index == 0 {
                            status |= errors;
                        }
                        if last && stamped {
                            status |= ADV_STAT_TS;
                        }
                        self.memory.put_u32(descriptor, 0);
                        self.memory.put_u32(descriptor + 4, 0);
                        self.memory.put_u32(descriptor + 8, status);
                        self.memory.put_u32(descriptor + 12, piece.len() as u32);
                    }
                }
                head = (head + 1) % count;
            }
            self.regs.insert(queue + DH, head as u32);
            self.raise(ICR_RXT0);
            true
        }

        pub fn deliver(&mut self, frame: &[u8]) -> bool {
            self.deliver_with(frame, 1, 0)
        }

        /// As QEMU's model does: an Ethernet frame of the EtherType ETQF 0 filters, PTP version 2, whose
        /// first byte is what TSYNCRXCFG says, when nothing's latched already.
        fn stamps(&mut self, frame: &[u8]) -> bool {
            let etqf = self.reg(ETQF0);
            if self.part != Part::I82576
                || etqf & ETQF_FILTER_ENABLE == 0
                || etqf & ETQF_1588 == 0
                || self.reg(TSYNCRXCTL) & TSYNC_ENABLED == 0
                || self.reg(TSYNCRXCTL) & TSYNC_VALID != 0
                || frame.len() < 14 + 40
                || u16::from_be_bytes([frame[12], frame[13]]) != etqf as u16
                || frame[15] & 15 != 2
                || u32::from(frame[14]) != (self.reg(TSYNCRXCFG) >> 8) & 255
            {
                return false;
            }
            let systim = self.systim();
            self.regs.insert(RXSTMPL, systim as u32);
            self.regs.insert(RXSTMPH, (systim >> 32) as u32);
            // Where QEMU's struct, with C's padding in it, has them.
            let ptp = &frame[14..];
            self.regs
                .insert(RXSATRL, u32::from_le_bytes([ptp[24], ptp[25], ptp[26], ptp[27]]));
            let sequence = u16::from_le_bytes([ptp[32], ptp[33]]);
            let high = u16::from_le_bytes([ptp[28], ptp[29]]);
            self.regs.insert(RXSATRH, u32::from(high) | u32::from(sequence) << 16);
            self.regs.insert(TSYNCRXCTL, self.reg(TSYNCRXCTL) | TSYNC_VALID);
            self.rx_stamps += 1;
            true
        }
    }

    pub struct NicRegs(pub Rc<RefCell<Nic>>);

    impl Regs for NicRegs {
        fn read(&mut self, offset: usize) -> u32 {
            self.0.borrow_mut().read(offset)
        }

        fn write(&mut self, offset: usize, value: u32) {
            self.0.borrow_mut().write(offset, value);
        }
    }

    pub fn memory(nic: &Rc<RefCell<Nic>>) -> SharedBytes<Nic> {
        SharedBytes(nic.clone(), |nic| &nic.memory, |nic| &mut nic.memory)
    }
}

pub mod gem {
    use super::*;
    use crate::ethernet::gem::*;

    pub const BASE: u64 = 0x8040_0000;

    /// A GEM as QEMU's model has it: it keeps a copy of the receive descriptor it's at, and only reads it again
    /// after taking a frame or when NWCTRL is written with receiving on.
    pub struct Gem {
        pub regs: HashMap<usize, u32>,
        pub memory: Bytes,
        pub sent: Vec<Vec<u8>>,
        rx_at: u64,
        rx_copy: [u32; 2],
        tx_at: u64,
        /// Queues past the first, and where each one's pointers are.
        pub extra_queues: usize,
        /// Frames sent from a queue nothing pointed anywhere.
        pub sent_from_nowhere: u32,
        /// How many transmit descriptors it leaves before getting round to them.
        pub tx_lag: usize,
    }

    impl Gem {
        pub fn new(mac: Option<[u8; 6]>, extra_queues: usize) -> Rc<RefCell<Self>> {
            let mut regs = HashMap::new();
            if let Some(mac) = mac {
                regs.insert(SPADDR1LO, u32::from_le_bytes([mac[0], mac[1], mac[2], mac[3]]));
                regs.insert(SPADDR1HI, u32::from_le_bytes([mac[4], mac[5], 0, 0]));
            }
            regs.insert(NWCFG, 0x0008_0000);
            regs.insert(DESCONF6, ((1u32 << extra_queues) - 1) << 1);
            regs.insert(0x030, ISR_ALL);
            Rc::new(RefCell::new(Self {
                regs,
                memory: Bytes::new(BASE, MEMORY),
                sent: Vec::new(),
                rx_at: 0,
                rx_copy: [0; 2],
                tx_at: 0,
                extra_queues,
                sent_from_nowhere: 0,
                tx_lag: 0,
            }))
        }

        pub fn reg(&self, offset: usize) -> u32 {
            self.regs.get(&offset).copied().unwrap_or(0)
        }

        fn refresh_rx(&mut self) {
            self.rx_copy = [self.memory.u32_at(self.rx_at), self.memory.u32_at(self.rx_at + 4)];
            if self.rx_copy[0] & 1 != 0 {
                self.regs
                    .insert(RXSTATUS, self.reg(RXSTATUS) | RXSTATUS_BUFFER_NOT_AVAILABLE);
                self.raise(ISR_RX_USED);
            }
        }

        fn raise(&mut self, cause: u32) {
            let unmasked = cause & !self.reg(0x030);
            self.regs.insert(ISR, self.reg(ISR) | unmasked);
        }

        pub fn interrupting(&self) -> bool {
            self.reg(ISR) != 0
        }

        pub fn read(&mut self, offset: usize) -> u32 {
            match offset {
                ISR => self.regs.insert(ISR, 0).unwrap_or(0),
                _ => self.reg(offset),
            }
        }

        pub fn write(&mut self, offset: usize, value: u32) {
            match offset {
                ISR => {}
                IER => {
                    self.regs.insert(0x030, self.reg(0x030) & !value);
                }
                IDR => {
                    self.regs.insert(0x030, self.reg(0x030) | value);
                }
                RXSTATUS | TXSTATUS => {
                    self.regs.insert(offset, self.reg(offset) & !value);
                }
                RXQBASE => {
                    self.regs.insert(offset, value);
                    self.rx_at = u64::from(value);
                }
                TXQBASE => {
                    self.regs.insert(offset, value);
                    self.tx_at = u64::from(value);
                }
                NWCTRL => {
                    self.regs.insert(offset, value);
                    if value & NWCTRL_RX_ENABLE != 0 {
                        self.refresh_rx();
                    }
                    if value & NWCTRL_TX_ENABLE == 0 {
                        self.tx_at = u64::from(self.reg(TXQBASE));
                    }
                    if value & NWCTRL_TX_START != 0 {
                        self.transmit();
                    }
                }
                _ => {
                    self.regs.insert(offset, value);
                }
            }
        }

        fn transmit(&mut self) {
            if self.reg(NWCTRL) & NWCTRL_TX_ENABLE == 0 {
                return;
            }
            // As QEMU's does: the last queue first, from wherever its pointer is.
            for queue in 0..self.extra_queues {
                let pointer = self.reg(TRANSMIT_Q1_PTR + 4 * queue);
                if pointer == 0 {
                    // What's at address 0 is anything at all.
                    self.sent_from_nowhere += 1;
                    continue;
                }
                assert_ne!(
                    self.memory.u32_at(u64::from(pointer) + 4) & 1 << 31,
                    0,
                    "an idle queue had something to send"
                );
            }
            let mut pending: usize = 0;
            let mut at = self.tx_at;
            while self.memory.u32_at(at + 4) & 1 << 31 == 0 {
                pending += 1;
                at = if self.memory.u32_at(at + 4) & 1 << 30 != 0 {
                    u64::from(self.reg(TXQBASE))
                } else {
                    at + 8
                };
                if pending > 64 {
                    break;
                }
            }
            for _ in 0..pending.saturating_sub(self.tx_lag) {
                let word0 = self.memory.u32_at(self.tx_at);
                let word1 = self.memory.u32_at(self.tx_at + 4);
                assert_ne!(word1 & 1 << 15, 0, "a frame in pieces");
                let length = (word1 & 0x1fff) as usize;
                self.sent.push(self.memory.slice(u64::from(word0), length).to_vec());
                self.memory.put_u32(self.tx_at + 4, word1 | 1 << 31);
                self.tx_at = if word1 & 1 << 30 != 0 {
                    u64::from(self.reg(TXQBASE))
                } else {
                    self.tx_at + 8
                };
                self.raise(ISR_TX_COMPLETE);
            }
        }

        /// A frame arriving, over `pieces` descriptors. Whether it was taken in.
        pub fn deliver_with(&mut self, frame: &[u8], pieces: usize) -> bool {
            if self.reg(NWCTRL) & NWCTRL_RX_ENABLE == 0 {
                return false;
            }
            let padded = frame.len().max(60);
            let mut data = frame.to_vec();
            data.resize(padded, 0);
            let chunk = data.len().div_ceil(pieces);
            for (index, piece) in data.chunks(chunk).enumerate() {
                if self.rx_copy[0] & 1 != 0 {
                    self.regs
                        .insert(RXSTATUS, self.reg(RXSTATUS) | RXSTATUS_BUFFER_NOT_AVAILABLE);
                    self.raise(ISR_RX_USED);
                    return false;
                }
                let address = u64::from(self.rx_copy[0] & !3);
                self.memory.slice_mut(address, piece.len()).copy_from_slice(piece);
                let mut status = 0;
                if index == 0 {
                    status |= 1 << 14;
                }
                if index + 1 == pieces {
                    status |= 1 << 15 | padded as u32;
                }
                let wrap = self.rx_copy[0] & 2 != 0;
                self.memory.put_u32(self.rx_at + 4, status);
                self.memory.put_u32(self.rx_at, self.rx_copy[0] | 1);
                self.rx_at = if wrap {
                    u64::from(self.reg(RXQBASE))
                } else {
                    self.rx_at + 8
                };
                self.refresh_rx();
            }
            self.raise(ISR_RX_COMPLETE);
            true
        }

        pub fn deliver(&mut self, frame: &[u8]) -> bool {
            self.deliver_with(frame, 1)
        }
    }

    pub struct GemRegs(pub Rc<RefCell<Gem>>);

    impl Regs for GemRegs {
        fn read(&mut self, offset: usize) -> u32 {
            self.0.borrow_mut().read(offset)
        }

        fn write(&mut self, offset: usize, value: u32) {
            self.0.borrow_mut().write(offset, value);
        }
    }

    pub fn memory(gem: &Rc<RefCell<Gem>>) -> SharedBytes<Gem> {
        SharedBytes(gem.clone(), |gem| &gem.memory, |gem| &mut gem.memory)
    }
}

pub mod lan9118 {
    use super::*;
    use crate::ethernet::lan9118::*;

    /// A LAN9118 as QEMU's model has it: FIFOs of words, a MAC behind a command register, and a PHY behind that.
    pub struct Chip {
        pub regs: HashMap<usize, u32>,
        pub mac_regs: [u32; 16],
        pub eeprom_mac: Option<[u8; 6]>,
        pub sent: Vec<Vec<u8>>,
        tx_words: Vec<u32>,
        rx_status: VecDeque<u32>,
        rx_data: VecDeque<u32>,
        pub resets: u32,
        /// How much the transmit data FIFO has room for, in bytes.
        pub tx_room: u32,
        pub link: bool,
        pub fast_forwards: u32,
        pub absent: bool,
    }

    /// QEMU's sizes: 176 statuses and 2640 words of data.
    pub const STATUSES: usize = 176;
    pub const DATA_WORDS: usize = 2640;

    impl Chip {
        pub fn new(eeprom_mac: Option<[u8; 6]>) -> Rc<RefCell<Self>> {
            let mut chip = Self {
                regs: HashMap::new(),
                mac_regs: [0; 16],
                eeprom_mac,
                sent: Vec::new(),
                tx_words: Vec::new(),
                rx_status: VecDeque::new(),
                rx_data: VecDeque::new(),
                resets: 0,
                tx_room: 4608,
                link: true,
                fast_forwards: 0,
                absent: false,
            };
            chip.reset();
            Rc::new(RefCell::new(chip))
        }

        fn reset(&mut self) {
            self.regs.clear();
            self.regs.insert(PMT_CTRL, PMT_CTRL_READY);
            self.regs.insert(FIFO_INT, 0x4800_0000);
            self.mac_regs = [0; 16];
            self.mac_regs[usize::from(MAC_CR)] = MAC_CR_PROMISCUOUS;
            if let Some(mac) = self.eeprom_mac {
                self.mac_regs[usize::from(MAC_ADDRL)] = u32::from_le_bytes([mac[0], mac[1], mac[2], mac[3]]);
                self.mac_regs[usize::from(MAC_ADDRH)] = u32::from_le_bytes([mac[4], mac[5], 0, 0]);
            }
            self.tx_words.clear();
            self.rx_status.clear();
            self.rx_data.clear();
        }

        pub fn reg(&self, offset: usize) -> u32 {
            self.regs.get(&offset).copied().unwrap_or(0)
        }

        fn update(&mut self) {
            if !self.rx_status.is_empty() {
                self.regs.insert(INT_STS, self.reg(INT_STS) | INT_RSFL);
            }
        }

        pub fn interrupting(&self) -> bool {
            self.reg(IRQ_CFG) & IRQ_CFG_ENABLE != 0 && self.reg(INT_STS) & self.reg(INT_EN) != 0
        }

        pub fn read(&mut self, offset: usize) -> u32 {
            if self.absent {
                return 0;
            }
            match offset {
                RX_DATA_FIFO => self.rx_data.pop_front().unwrap_or_else(|| {
                    self.regs.insert(INT_STS, self.reg(INT_STS) | INT_RXE);
                    0
                }),
                RX_STATUS_FIFO => self.rx_status.pop_front().unwrap_or(0),
                ID_REV => 0x0118_0001,
                BYTE_TEST => BYTE_TEST_VALUE,
                RX_FIFO_INF => (self.rx_status.len() as u32) << 16 | (4 * self.rx_data.len()) as u32,
                TX_FIFO_INF => self.tx_room,
                MAC_CSR_CMD => self.reg(MAC_CSR_CMD) & !MAC_CSR_BUSY,
                _ => self.reg(offset),
            }
        }

        pub fn write(&mut self, offset: usize, value: u32) {
            match offset {
                TX_DATA_FIFO => self.push_tx(value),
                HW_CFG if value & HW_CFG_SOFT_RESET != 0 => {
                    self.resets += 1;
                    self.reset();
                }
                // Cleared until the next frame raises it, as QEMU's does, whatever's still in the FIFO.
                INT_STS => {
                    self.regs.insert(INT_STS, self.reg(INT_STS) & !value);
                }
                RX_DP_CTRL if value & RX_DP_FAST_FORWARD != 0 => {
                    // The frame whose status was read last: its words are all there, as statuses only come
                    // once a frame's whole.
                    let words = self.regs.remove(&0x1000).unwrap_or(0) as usize;
                    for _ in 0..words {
                        self.rx_data.pop_front();
                    }
                    self.fast_forwards += 1;
                }
                MAC_CSR_CMD => {
                    let register = (value & 0xf) as usize;
                    if value & MAC_CSR_BUSY != 0 {
                        if value & MAC_CSR_READ != 0 {
                            self.regs.insert(MAC_CSR_DATA, self.mac_read(register));
                        } else {
                            self.mac_write(register, self.reg(MAC_CSR_DATA));
                        }
                    }
                    self.regs.insert(MAC_CSR_CMD, value & 0x4000_000f);
                }
                _ => {
                    self.regs.insert(offset, value);
                }
            }
        }

        fn mac_read(&self, register: usize) -> u32 {
            self.mac_regs[register]
        }

        fn mac_write(&mut self, register: usize, value: u32) {
            if register == usize::from(MAC_MII_ACC) {
                let phy_register = value >> 6 & 31;
                let data = if value >> 11 & 31 != 1 {
                    0xffff
                } else if phy_register == u32::from(PHY_STATUS) {
                    if self.link { 0x782d } else { 0x7809 }
                } else {
                    0
                };
                if value & 2 == 0 {
                    self.mac_regs[usize::from(MAC_MII_DATA)] = data;
                }
                self.mac_regs[register] = value & !1;
                return;
            }
            self.mac_regs[register] = value;
        }

        fn push_tx(&mut self, value: u32) {
            self.tx_words.push(value);
            let command_a = self.tx_words[0];
            let length = (command_a & 0x7ff) as usize;
            assert_ne!(command_a & 1 << 13, 0, "a frame not starting with its first segment");
            if self.tx_words.len() == 2 + length.div_ceil(4) {
                assert_ne!(command_a & 1 << 12, 0, "a frame in more than one segment");
                assert_eq!(self.tx_words[1] & 0x7ff, length as u32, "command B's length isn't A's");
                // QEMU's sends whether or not the MAC's transmitter is on.
                let mut frame = Vec::new();
                for word in &self.tx_words[2..] {
                    frame.extend_from_slice(&word.to_le_bytes());
                }
                frame.truncate(length);
                self.sent.push(frame);
                self.tx_words.clear();
            }
        }

        /// A frame arriving, as the chip writes it: its data and check sequence, then its status. `error` sets
        /// the status's error bit. Whether it was taken in.
        pub fn deliver_with(&mut self, frame: &[u8], error: bool) -> bool {
            let control = self.mac_regs[usize::from(MAC_CR)];
            if control & MAC_CR_RXEN == 0 || self.rx_status.len() == STATUSES {
                return false;
            }
            let mut bytes = frame.to_vec();
            bytes.extend_from_slice(&[0xde, 0xad, 0xbe, 0xef]);
            let words = bytes.len().div_ceil(4);
            if DATA_WORDS - self.rx_data.len() < words {
                return false;
            }
            for chunk in bytes.chunks(4) {
                let mut word = [0; 4];
                word[..chunk.len()].copy_from_slice(chunk);
                self.rx_data.push_back(u32::from_le_bytes(word));
            }
            let status = (bytes.len() as u32) << 16 | if error { 1 << 15 } else { 0 };
            self.rx_status.push_back(status);
            self.update();
            true
        }

        pub fn deliver(&mut self, frame: &[u8]) -> bool {
            self.deliver_with(frame, false)
        }

        /// What reading a status leaves to fast-forward past, which the model needs to know.
        fn note_status(&mut self, status: u32) {
            let words = ((status >> 16 & 0x3fff) as usize).div_ceil(4);
            self.regs.insert(0x1000, words as u32);
        }
    }

    pub struct ChipRegs(pub Rc<RefCell<Chip>>);

    impl Regs for ChipRegs {
        fn read(&mut self, offset: usize) -> u32 {
            let mut chip = self.0.borrow_mut();
            let value = chip.read(offset);
            if offset == RX_STATUS_FIFO {
                chip.note_status(value);
            }
            value
        }

        fn write(&mut self, offset: usize, value: u32) {
            self.0.borrow_mut().write(offset, value);
        }
    }
}
