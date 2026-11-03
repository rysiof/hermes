//! A model of a virtio device, for tests, working from the rings as a device has to: it knows only
//! what it's told through registers and what it reads in memory, and can be told to lie.

use super::SharedMemory;
use super::queue::RingAddresses;
use super::transport::{Area, MmioTransport, PciLayout, PciTransport, Registers};
use std::boxed::Box;
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;
use std::vec;
use std::vec::Vec;

/// Plain bytes as shared memory, which keeps watch on the order barriers come in.
pub struct PlainMemory {
    base: u64,
    bytes: Vec<u8>,
    dirty: Cell<bool>,
    avail_idx: Option<usize>,
    idx_stores: u32,
    published_without_barrier: u32,
    used_idx: Option<usize>,
    used_ring: usize,
    idx_read: Cell<bool>,
    read_without_barrier: Cell<u32>,
    saw_used_read: Cell<bool>,
}

impl PlainMemory {
    pub fn new(base: u64, size: usize) -> Self {
        Self {
            base,
            bytes: vec![0; size],
            dirty: Cell::new(false),
            avail_idx: None,
            idx_stores: 0,
            published_without_barrier: 0,
            used_idx: None,
            used_ring: 0,
            idx_read: Cell::new(false),
            read_without_barrier: Cell::new(0),
            saw_used_read: Cell::new(false),
        }
    }

    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    pub fn bytes_mut(&mut self) -> &mut [u8] {
        &mut self.bytes
    }

    /// From now on, a store here with others not yet behind a barrier gets counted.
    pub fn watch_avail_idx(&mut self, offset: usize) {
        self.avail_idx = Some(offset);
    }

    pub fn idx_stores(&self) -> u32 {
        self.idx_stores
    }

    pub fn published_without_barrier(&self) -> u32 {
        self.published_without_barrier
    }

    /// True if something has been stored since the last barrier.
    pub fn unfenced_writes(&self) -> bool {
        self.dirty.get()
    }

    /// From now on, reading a used element with no barrier since reading the index gets counted.
    pub fn watch_used(&mut self, used_idx: usize, used_ring: usize) {
        self.used_idx = Some(used_idx);
        self.used_ring = used_ring;
    }

    pub fn read_without_barrier(&self) -> u32 {
        self.read_without_barrier.get()
    }

    pub fn saw_used_read(&self) -> bool {
        self.saw_used_read.get()
    }

    fn stored(&mut self, offset: usize) {
        if self.avail_idx == Some(offset) {
            self.idx_stores += 1;
            if self.dirty.get() {
                self.published_without_barrier += 1;
            }
        }
        self.dirty.set(true);
    }
}

impl SharedMemory for PlainMemory {
    fn base(&self) -> u64 {
        self.base
    }

    fn size(&self) -> usize {
        self.bytes.len()
    }

    fn load16(&self, offset: usize) -> u16 {
        if self.used_idx == Some(offset) {
            self.idx_read.set(true);
        }
        u16::from_le_bytes(self.bytes[offset..offset + 2].try_into().unwrap())
    }

    fn load32(&self, offset: usize) -> u32 {
        if self.used_idx.is_some() && offset >= self.used_ring {
            self.saw_used_read.set(true);
            if self.idx_read.get() {
                self.read_without_barrier.set(self.read_without_barrier.get() + 1);
            }
        }
        u32::from_le_bytes(self.bytes[offset..offset + 4].try_into().unwrap())
    }

    fn store16(&mut self, offset: usize, value: u16) {
        self.bytes[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
        self.stored(offset);
    }

    fn store32(&mut self, offset: usize, value: u32) {
        self.bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
        self.stored(offset);
    }

    fn read(&self, offset: usize, out: &mut [u8]) {
        out.copy_from_slice(&self.bytes[offset..offset + out.len()]);
    }

    fn write(&mut self, offset: usize, data: &[u8]) {
        self.bytes[offset..offset + data.len()].copy_from_slice(data);
        self.stored(offset);
    }

    fn barrier(&self) {
        self.dirty.set(false);
        self.idx_read.set(false);
    }
}

/// A chain as a device finds it.
#[derive(Debug, Clone)]
pub struct Chain {
    pub head: u16,
    /// Address, length, and whether the device is to write it.
    pub segments: Vec<(u64, u32, bool)>,
}

/// A device's view of one queue, knowing nothing of the driver's own state.
#[derive(Clone)]
pub struct DeviceQueue {
    desc: usize,
    avail: usize,
    used: usize,
    size: u16,
    last_avail: u16,
    used_idx: u16,
}

impl DeviceQueue {
    pub fn new(rings: RingAddresses, size: u16, base: u64) -> Self {
        Self {
            desc: (rings.desc - base) as usize,
            avail: (rings.avail - base) as usize,
            used: (rings.used - base) as usize,
            size,
            last_avail: 0,
            used_idx: 0,
        }
    }

    fn load16(memory: &[u8], at: usize) -> u16 {
        u16::from_le_bytes(memory[at..at + 2].try_into().unwrap())
    }

    fn load32(memory: &[u8], at: usize) -> u32 {
        u32::from_le_bytes(memory[at..at + 4].try_into().unwrap())
    }

    pub fn avail_flags(&self, memory: &[u8]) -> u16 {
        Self::load16(memory, self.avail)
    }

    pub fn avail_idx_offset(&self) -> usize {
        self.avail + 2
    }

    pub fn used_idx_offset(&self) -> usize {
        self.used + 2
    }

    pub fn used_ring_offset(&self) -> usize {
        self.used + 4
    }

    pub fn set_used_flags(&self, memory: &mut [u8], flags: u16) {
        memory[self.used..self.used + 2].copy_from_slice(&flags.to_le_bytes());
    }

    pub fn set_used_idx(&self, memory: &mut [u8], idx: u16) {
        memory[self.used + 2..self.used + 4].copy_from_slice(&idx.to_le_bytes());
    }

    /// Takes the next chain, if the driver has published one. A driver's chain that goes round in
    /// a circle, or runs off the table, ends the test.
    pub fn pop(&mut self, memory: &[u8]) -> Option<Chain> {
        if Self::load16(memory, self.avail + 2) == self.last_avail {
            return None;
        }
        let slot = usize::from(self.last_avail) % usize::from(self.size);
        self.last_avail = self.last_avail.wrapping_add(1);
        let head = Self::load16(memory, self.avail + 4 + 2 * slot);
        assert!(head < self.size, "the driver published descriptor {head}");
        let mut segments = Vec::new();
        let mut index = head;
        loop {
            assert!(segments.len() < usize::from(self.size), "a chain with a loop in it");
            let at = self.desc + 16 * usize::from(index);
            let low = u64::from(Self::load32(memory, at));
            let high = u64::from(Self::load32(memory, at + 4));
            let len = Self::load32(memory, at + 8);
            let flags = Self::load16(memory, at + 12);
            segments.push((high << 32 | low, len, flags & 2 != 0));
            if flags & 1 == 0 {
                break;
            }
            index = Self::load16(memory, at + 14);
            assert!(index < self.size, "a chain leads to descriptor {index}");
        }
        Some(Chain { head, segments })
    }

    /// Reports a request finished, with whatever values it's given.
    pub fn push(&mut self, memory: &mut [u8], id: u32, len: u32) {
        let slot = usize::from(self.used_idx) % usize::from(self.size);
        let at = self.used + 4 + 8 * slot;
        memory[at..at + 4].copy_from_slice(&id.to_le_bytes());
        memory[at + 4..at + 8].copy_from_slice(&len.to_le_bytes());
        self.used_idx = self.used_idx.wrapping_add(1);
        memory[self.used + 2..self.used + 4].copy_from_slice(&self.used_idx.to_le_bytes());
    }
}

/// What the model is a model of.
pub enum Personality {
    Silent,
    Rng {
        next: u8,
        /// The most it hands over per request.
        limit: Option<u32>,
    },
    Disk {
        data: Vec<u8>,
        /// Type, sector and data length of each request seen.
        log: Vec<(u32, u64, u32)>,
        /// What to answer instead of doing the request.
        status: Option<u8>,
        /// What to claim to have written, if not the truth.
        claim: Option<u32>,
        /// Leave the status byte alone.
        no_status: bool,
    },
    Net {
        rx_buffers: VecDeque<Chain>,
        tx: Vec<Vec<u8>>,
    },
    Custom(Box<dyn Device>),
}

/// A way of lying, used once.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Lie {
    None,
    Id(u32),
    Len(u32),
    Jump(u16),
}

pub struct State {
    pub memory: PlainMemory,
    pub device_id: u32,
    pub version: u32,
    pub offered: u64,
    pub accepted: u64,
    pub refuse_features: bool,
    device_sel: u32,
    driver_sel: u32,
    pub status: u8,
    pub resets: u32,
    queue_sel: usize,
    pub queue_max: [u16; QUEUES],
    /// How many queues it says it has on PCI.
    pub queue_count: u16,
    queue_size: [u16; QUEUES],
    rings: [[u64; 3]; QUEUES],
    pub queues: [Option<DeviceQueue>; QUEUES],
    pub notifies: [u32; QUEUES],
    pub notified_with_unfenced_writes: u32,
    pub config: Vec<u8>,
    pub generation: u32,
    pub restless_config: bool,
    pub personality: Personality,
    /// How many barriers go by before it does what it was notified of.
    pub delay: u32,
    waiting: [bool; QUEUES],
    pub lie: Lie,
    pub never_stops_resetting: bool,
    /// What an interrupt would be for, which reading the status clears, and how many it's raised.
    pub interrupt: u32,
    pub interrupts: u32,
}

/// The most queues a model has, which is a sound device's.
pub const QUEUES: usize = 4;

/// A device whose behaviour is a test's own, given each chain the driver publishes.
pub trait Device {
    fn handle(&mut self, state: &mut State, queue: usize, chain: Chain);
}

pub const BASE: u64 = 0x4000_0000;

pub type Shared = Rc<RefCell<State>>;

pub fn new_device(device_id: u32, offered: u64, config: Vec<u8>, personality: Personality, memory: usize) -> Shared {
    Rc::new(RefCell::new(State {
        memory: PlainMemory::new(BASE, memory),
        device_id,
        version: 2,
        offered,
        accepted: 0,
        refuse_features: false,
        device_sel: 0,
        driver_sel: 0,
        status: 0,
        resets: 0,
        queue_sel: 0,
        queue_max: [64, 64, 0, 0],
        queue_count: 2,
        queue_size: [0; QUEUES],
        rings: [[0; 3]; QUEUES],
        queues: [None, None, None, None],
        notifies: [0; QUEUES],
        notified_with_unfenced_writes: 0,
        config,
        generation: 0,
        restless_config: false,
        personality,
        delay: 0,
        waiting: [false; QUEUES],
        lie: Lie::None,
        never_stops_resetting: false,
        interrupt: 0,
        interrupts: 0,
    }))
}

impl State {
    fn reset(&mut self) {
        self.resets += 1;
        self.status = u8::from(self.never_stops_resetting);
        self.accepted = 0;
        self.queues = [None, None, None, None];
        self.waiting = [false; QUEUES];
        self.interrupt = 0;
    }

    fn set_status(&mut self, value: u8) {
        if value == 0 {
            self.reset();
        } else if value & super::STATUS_FEATURES_OK != 0 && self.refuse_features {
            self.status = value & !super::STATUS_FEATURES_OK;
        } else {
            self.status = value;
        }
    }

    fn enable(&mut self) {
        let q = self.queue_sel;
        let [desc, avail, used] = self.rings[q];
        let rings = RingAddresses { desc, avail, used };
        self.queues[q] = Some(DeviceQueue::new(rings, self.queue_size[q], BASE));
    }

    fn notify(&mut self, queue: usize) {
        self.notifies[queue] += 1;
        if self.memory.unfenced_writes() {
            self.notified_with_unfenced_writes += 1;
        }
        self.waiting[queue] = true;
        if self.delay == 0 {
            self.service();
        }
    }

    /// Called by the memory when a barrier goes by, which is the model's clock.
    fn tick(&mut self) {
        if self.delay > 0 {
            self.delay -= 1;
            if self.delay == 0 {
                self.service();
            }
        }
    }

    fn service(&mut self) {
        for queue in 0..QUEUES {
            if self.waiting[queue] {
                self.waiting[queue] = false;
                while let Some(chain) = self.pop(queue) {
                    self.handle(queue, chain);
                }
            }
        }
    }

    fn pop(&mut self, queue: usize) -> Option<Chain> {
        let device = self.queues[queue].as_mut()?;
        device.pop(self.memory.bytes())
    }

    /// Finishes a request, unless it's time for a lie.
    pub fn push(&mut self, queue: usize, id: u32, len: u32) {
        let lie = self.lie;
        self.lie = Lie::None;
        let device = self.queues[queue].as_mut().unwrap();
        // As a device does, unless the driver's asked it not to.
        if device.avail_flags(self.memory.bytes()) & 1 == 0 {
            self.interrupt |= 1;
            self.interrupts += 1;
        }
        match lie {
            Lie::None => device.push(self.memory.bytes_mut(), id, len),
            Lie::Id(id) => device.push(self.memory.bytes_mut(), id, len),
            Lie::Len(len) => device.push(self.memory.bytes_mut(), id, len),
            Lie::Jump(by) => {
                device.push(self.memory.bytes_mut(), id, len);
                let device = self.queues[queue].as_ref().unwrap();
                let idx = device.used_idx_offset();
                let now = u16::from_le_bytes(self.memory.bytes()[idx..idx + 2].try_into().unwrap());
                device.set_used_idx(self.memory.bytes_mut(), now.wrapping_add(by));
            }
        }
    }

    pub fn slice(&self, address: u64, len: u32) -> std::ops::Range<usize> {
        let start = (address - BASE) as usize;
        start..start + len as usize
    }

    fn handle(&mut self, queue: usize, chain: Chain) {
        let personality = core::mem::replace(&mut self.personality, Personality::Silent);
        self.personality = match personality {
            Personality::Silent => Personality::Silent,
            Personality::Custom(mut device) => {
                device.handle(self, queue, chain);
                Personality::Custom(device)
            }
            Personality::Rng { mut next, limit } => {
                let (address, len, writes) = chain.segments[0];
                assert!(writes, "a random number device has nothing to read");
                let give = limit.map_or(len, |limit| limit.min(len));
                for at in self.slice(address, give) {
                    self.memory.bytes_mut()[at] = next;
                    next = next.wrapping_add(1);
                }
                self.push(queue, chain.head.into(), give);
                Personality::Rng { next, limit }
            }
            Personality::Disk {
                mut data,
                mut log,
                status,
                claim,
                no_status,
            } => {
                let header = self.slice(chain.segments[0].0, chain.segments[0].1);
                assert_eq!(header.len(), 16);
                assert!(!chain.segments[0].2);
                let bytes = &self.memory.bytes()[header];
                let kind = u32::from_le_bytes(bytes[0..4].try_into().unwrap());
                let sector = u64::from_le_bytes(bytes[8..16].try_into().unwrap());
                let last = *chain.segments.last().unwrap();
                assert_eq!(last.1, 1, "the status is one byte");
                assert!(last.2);
                let middle = &chain.segments[1..chain.segments.len() - 1];
                let total: u32 = middle.iter().map(|s| s.1).sum();
                log.push((kind, sector, total));
                let mut written = 1;
                let mut answer = status.unwrap_or(0);
                if status.is_none() && kind != 4 {
                    let mut at = sector as usize * 512;
                    for &(address, len, writes) in middle {
                        let range = self.slice(address, len);
                        if at + range.len() > data.len() {
                            answer = 1;
                            break;
                        }
                        if kind == 0 {
                            assert!(writes);
                            self.memory.bytes_mut()[range.clone()].copy_from_slice(&data[at..at + range.len()]);
                            written += len;
                        } else {
                            assert!(!writes);
                            data[at..at + range.len()].copy_from_slice(&self.memory.bytes()[range.clone()]);
                        }
                        at += range.len();
                    }
                }
                if !no_status {
                    let status_at = self.slice(last.0, 1).start;
                    self.memory.bytes_mut()[status_at] = answer;
                }
                self.push(queue, chain.head.into(), claim.unwrap_or(written));
                Personality::Disk {
                    data,
                    log,
                    status,
                    claim,
                    no_status,
                }
            }
            Personality::Net { mut rx_buffers, mut tx } => {
                if queue == 0 {
                    rx_buffers.push_back(chain);
                } else {
                    let mut frame = Vec::new();
                    for &(address, len, writes) in &chain.segments {
                        assert!(!writes);
                        frame.extend_from_slice(&self.memory.bytes()[self.slice(address, len)]);
                    }
                    tx.push(frame);
                    self.push(queue, chain.head.into(), 0);
                }
                Personality::Net { rx_buffers, tx }
            }
        };
    }

    /// Delivers a frame to a network device's next receive buffer, if it has one, with `header`
    /// bytes in front of it, and returns whether it did.
    pub fn deliver(&mut self, header: &[u8], frame: &[u8]) -> bool {
        let chain = match &mut self.personality {
            Personality::Net { rx_buffers, .. } => rx_buffers.pop_front(),
            _ => panic!("not a network device"),
        };
        let Some(chain) = chain else {
            return false;
        };
        let (address, len, writes) = chain.segments[0];
        assert!(writes);
        assert!(
            header.len() + frame.len() <= len as usize,
            "the driver's buffer is too small"
        );
        let start = (address - BASE) as usize;
        self.memory.bytes_mut()[start..start + header.len()].copy_from_slice(header);
        let body = start + header.len();
        self.memory.bytes_mut()[body..body + frame.len()].copy_from_slice(frame);
        self.push(0, chain.head.into(), (header.len() + frame.len()) as u32);
        true
    }
}

/// The model's memory, as a driver holds it.
pub struct ModelMemory(pub Shared);

impl SharedMemory for ModelMemory {
    fn base(&self) -> u64 {
        BASE
    }

    fn size(&self) -> usize {
        self.0.borrow().memory.size()
    }

    fn load16(&self, offset: usize) -> u16 {
        self.0.borrow().memory.load16(offset)
    }

    fn load32(&self, offset: usize) -> u32 {
        self.0.borrow().memory.load32(offset)
    }

    fn store16(&mut self, offset: usize, value: u16) {
        self.0.borrow_mut().memory.store16(offset, value);
    }

    fn store32(&mut self, offset: usize, value: u32) {
        self.0.borrow_mut().memory.store32(offset, value);
    }

    fn read(&self, offset: usize, out: &mut [u8]) {
        self.0.borrow().memory.read(offset, out);
    }

    fn write(&mut self, offset: usize, data: &[u8]) {
        self.0.borrow_mut().memory.write(offset, data);
    }

    fn barrier(&self) {
        let mut state = self.0.borrow_mut();
        state.memory.barrier();
        state.tick();
    }
}

/// How many looks at a device a test can afford. The real thing is much bigger.
const MODEL_POLLS: u32 = 2000;

/// The model's registers on the MMIO transport.
pub struct MmioRegisters(pub Shared);

impl Registers for MmioRegisters {
    const POLLS: u32 = MODEL_POLLS;

    fn read8(&self, offset: usize) -> u8 {
        let state = self.0.borrow();
        state.config[offset - 0x100]
    }

    fn read16(&self, offset: usize) -> u16 {
        let state = self.0.borrow();
        let at = offset - 0x100;
        u16::from_le_bytes(state.config[at..at + 2].try_into().unwrap())
    }

    fn read32(&self, offset: usize) -> u32 {
        let mut state = self.0.borrow_mut();
        match offset {
            0x000 => 0x7472_6976,
            0x004 => state.version,
            0x008 => state.device_id,
            0x010 => (state.offered >> (32 * state.device_sel)) as u32,
            0x034 => u32::from(state.queue_max[state.queue_sel]),
            0x060 => state.interrupt,
            0x070 => u32::from(state.status),
            0x0fc => {
                if state.restless_config {
                    state.generation += 1;
                }
                state.generation
            }
            at if at >= 0x100 => {
                let at = at - 0x100;
                u32::from_le_bytes(state.config[at..at + 4].try_into().unwrap())
            }
            other => panic!("read of register {other:#x}"),
        }
    }

    fn write8(&mut self, offset: usize, _value: u8) {
        panic!("MMIO registers are written 32 bits at a time: {offset:#x}");
    }

    fn write16(&mut self, offset: usize, _value: u16) {
        panic!("MMIO registers are written 32 bits at a time: {offset:#x}");
    }

    fn write32(&mut self, offset: usize, value: u32) {
        let mut state = self.0.borrow_mut();
        let q = state.queue_sel;
        match offset {
            0x014 => state.device_sel = value,
            0x020 => {
                let shift = 32 * state.driver_sel;
                state.accepted |= u64::from(value) << shift;
            }
            0x024 => state.driver_sel = value,
            0x030 => state.queue_sel = value as usize,
            0x038 => state.queue_size[q] = value as u16,
            0x044 => state.enable(),
            0x050 => state.notify(value as usize),
            0x064 => state.interrupt &= !value,
            0x070 => state.set_status(value as u8),
            0x080 => state.rings[q][0] = u64::from(value) | state.rings[q][0] & !0xffff_ffff,
            0x084 => state.rings[q][0] = u64::from(value) << 32 | state.rings[q][0] & 0xffff_ffff,
            0x090 => state.rings[q][1] = u64::from(value) | state.rings[q][1] & !0xffff_ffff,
            0x094 => state.rings[q][1] = u64::from(value) << 32 | state.rings[q][1] & 0xffff_ffff,
            0x0a0 => state.rings[q][2] = u64::from(value) | state.rings[q][2] & !0xffff_ffff,
            0x0a4 => state.rings[q][2] = u64::from(value) << 32 | state.rings[q][2] & 0xffff_ffff,
            other => panic!("write of register {other:#x}"),
        }
    }
}

const PCI_ISR: usize = 0x1000;
const PCI_DEVICE: usize = 0x2000;
const PCI_NOTIFY: usize = 0x3000;
const PCI_MULTIPLIER: u32 = 4;

/// The model's registers in a PCI memory region.
pub struct PciRegisters(pub Shared);

impl Registers for PciRegisters {
    const POLLS: u32 = MODEL_POLLS;

    fn read8(&self, offset: usize) -> u8 {
        let mut state = self.0.borrow_mut();
        match offset {
            0x14 => state.status,
            0x15 => {
                if state.restless_config {
                    state.generation += 1;
                }
                state.generation as u8
            }
            PCI_ISR => core::mem::take(&mut state.interrupt) as u8,
            at if at >= PCI_DEVICE => state.config[at - PCI_DEVICE],
            other => panic!("read of register {other:#x}"),
        }
    }

    fn read16(&self, offset: usize) -> u16 {
        let state = self.0.borrow();
        match offset {
            0x12 => state.queue_count,
            0x18 => state.queue_max[state.queue_sel],
            0x1e => state.queue_sel as u16,
            at if at >= PCI_DEVICE => {
                let at = at - PCI_DEVICE;
                u16::from_le_bytes(state.config[at..at + 2].try_into().unwrap())
            }
            other => panic!("read of register {other:#x}"),
        }
    }

    fn read32(&self, offset: usize) -> u32 {
        let state = self.0.borrow();
        match offset {
            0x04 => (state.offered >> (32 * state.device_sel)) as u32,
            at if at >= PCI_DEVICE => {
                let at = at - PCI_DEVICE;
                u32::from_le_bytes(state.config[at..at + 4].try_into().unwrap())
            }
            other => panic!("read of register {other:#x}"),
        }
    }

    fn write8(&mut self, offset: usize, value: u8) {
        assert_eq!(offset, 0x14, "the only byte written is the status");
        self.0.borrow_mut().set_status(value);
    }

    fn write16(&mut self, offset: usize, value: u16) {
        let mut state = self.0.borrow_mut();
        let q = state.queue_sel;
        match offset {
            0x16 => state.queue_sel = usize::from(value),
            0x18 => state.queue_size[q] = value,
            0x1c => state.enable(),
            at if at >= PCI_NOTIFY => {
                assert_eq!(
                    (at - PCI_NOTIFY) as u32,
                    u32::from(value) * PCI_MULTIPLIER,
                    "the wrong place to notify"
                );
                state.notify(usize::from(value));
            }
            other => panic!("write of register {other:#x}"),
        }
    }

    fn write32(&mut self, offset: usize, value: u32) {
        let mut state = self.0.borrow_mut();
        let q = state.queue_sel;
        match offset {
            0x00 => state.device_sel = value,
            0x08 => state.driver_sel = value,
            0x0c => {
                let shift = 32 * state.driver_sel;
                state.accepted |= u64::from(value) << shift;
            }
            0x20 => state.rings[q][0] = u64::from(value) | state.rings[q][0] & !0xffff_ffff,
            0x24 => state.rings[q][0] = u64::from(value) << 32 | state.rings[q][0] & 0xffff_ffff,
            0x28 => state.rings[q][1] = u64::from(value) | state.rings[q][1] & !0xffff_ffff,
            0x2c => state.rings[q][1] = u64::from(value) << 32 | state.rings[q][1] & 0xffff_ffff,
            0x30 => state.rings[q][2] = u64::from(value) | state.rings[q][2] & !0xffff_ffff,
            0x34 => state.rings[q][2] = u64::from(value) << 32 | state.rings[q][2] & 0xffff_ffff,
            other => panic!("write of register {other:#x}"),
        }
    }
}

pub fn mmio(state: &Shared) -> MmioTransport<MmioRegisters> {
    MmioTransport::new(MmioRegisters(state.clone()))
}

pub fn pci(state: &Shared) -> PciTransport<PciRegisters> {
    let device_id = state.borrow().device_id;
    let layout = PciLayout {
        bar: 4,
        common: Area {
            offset: 0,
            length: 0x1000,
        },
        notify: Area {
            offset: PCI_NOTIFY as u32,
            length: 0x1000,
        },
        notify_multiplier: PCI_MULTIPLIER,
        device: Area {
            offset: PCI_DEVICE as u32,
            length: 0x1000,
        },
        isr: Area {
            offset: PCI_ISR as u32,
            length: 4,
        },
    };
    PciTransport::new(PciRegisters(state.clone()), layout, device_id)
}

/// Runs a test against both transports, as both have to get all of it right.
macro_rules! on_both_transports {
    ($test:ident) => {
        #[test]
        fn $test() {
            mod_scenarios::$test($crate::virtio::model::mmio);
            mod_scenarios::$test($crate::virtio::model::pci);
        }
    };
}
pub(crate) use on_both_transports;
