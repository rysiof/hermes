//! NVM Express, as Zephyr's `drivers/disk/nvme`: a controller's admin queue, Identify, one I/O queue pair,
//! and Read, Write and Flush moved through pages the controller is told of by PRPs. No hardware here: the
//! registers are a [`Regs`] and the memory it shares a [`SharedMemory`], so all of it runs on the host
//! against a model of a controller, and on QEMU's `nvme` through `hermes_drivers::storage::nvme`.
//!
//! Every transfer goes through a buffer of [`DATA_SIZE`] bytes in the shared memory, so what a caller hands
//! over can be anywhere, at the cost of a copy, and a bigger transfer is several commands. The buffer is
//! page-aligned, so a transfer of one page has PRP1 alone, of two PRP1 and PRP2, and of more PRP2 pointing at
//! a list of the rest: [`prps`] is that rule, for any address.
//!
//! One command is outstanding at a time. A completion is taken by its phase tag, which the controller
//! inverts each time round the queue. A command given up on still owns the data buffer and the PRP list
//! until it completes, so nothing more is sent until it has: the next command waits for it first, and fails
//! as it did if it still doesn't come. Each command has its own time, from [`Wait::begin`].

use super::{SECTOR_SIZE, StorageError};
use crate::regs::Regs;
use crate::virtio::SharedMemory;

/// How long to go on waiting. `begin` starts a command's time, and `wait` is called each time what's waited
/// for hasn't happened yet, and says whether to go on.
pub trait Wait {
    fn begin(&mut self);
    fn wait(&mut self) -> bool;
}

/// A command's time, by a clock in milliseconds: each command starts it again, as Zephyr's
/// `NVME_REQUEST_TIMEOUT` is for each request.
#[derive(Clone, Copy, Debug)]
pub struct Deadline {
    timeout_ms: u64,
    at: u64,
}

impl Deadline {
    pub const fn new(timeout_ms: u64, now: u64) -> Self {
        Self {
            timeout_ms,
            at: now.saturating_add(timeout_ms),
        }
    }

    /// A command's starting now.
    pub fn begin(&mut self, now: u64) {
        self.at = now.saturating_add(self.timeout_ms);
    }

    /// Whether its time's up.
    pub fn passed(&self, now: u64) -> bool {
        now >= self.at
    }
}

/// Registers, by offset into the first region.
pub mod reg {
    pub const CAP: usize = 0x00;
    pub const VS: usize = 0x08;
    pub const INTMS: usize = 0x0c;
    pub const INTMC: usize = 0x10;
    pub const CC: usize = 0x14;
    pub const CSTS: usize = 0x1c;
    pub const AQA: usize = 0x24;
    pub const ASQ: usize = 0x28;
    pub const ACQ: usize = 0x30;
    pub const DOORBELLS: usize = 0x1000;
}

const CC_ENABLE: u32 = 1 << 0;
/// 64-byte submission entries and 16-byte completion entries, as powers of two.
const CC_ENTRY_SIZES: u32 = 6 << 16 | 4 << 20;
const CSTS_READY: u32 = 1 << 0;
const CSTS_FATAL: u32 = 1 << 1;

/// The page size, which is the smallest every controller takes: CC.MPS is 0.
pub const PAGE: usize = 4096;
const SQ_ENTRY: usize = 64;
const CQ_ENTRY: usize = 16;
/// The admin queue's entries, each way.
pub const ADMIN_ENTRIES: usize = 16;
/// The most entries an I/O queue can have here: its submission queue fills four pages.
pub const MAX_IO_ENTRIES: usize = 256;
/// The most namespaces kept track of.
pub const MAX_NAMESPACES: usize = 16;

/// Where everything is in the shared memory, which is page-aligned.
pub mod layout {
    use super::*;
    pub const ADMIN_SQ: usize = 0;
    pub const ADMIN_CQ: usize = PAGE;
    pub const IDENTIFY: usize = 2 * PAGE;
    pub const PRP_LIST: usize = 3 * PAGE;
    pub const IO_CQ: usize = 4 * PAGE;
    pub const IO_SQ: usize = 5 * PAGE;
    pub const DATA: usize = IO_SQ + MAX_IO_ENTRIES * SQ_ENTRY;
    /// Where each completion queue's head and phase are kept for an interrupt handler to look at, past the
    /// admin queue's entries in its page, which the controller never reads.
    pub const ADMIN_MIRROR: usize = ADMIN_SQ + 0xf00;
    pub const IO_MIRROR: usize = ADMIN_SQ + 0xf04;
}

const MIRROR_VALID: u32 = 1 << 31;

/// Whether either completion queue has a completion that hasn't been taken yet, by the heads and phases
/// [`Nvme`] keeps in the memory, for an interrupt handler on a shared line to tell if it was this
/// controller's. It only reads.
pub fn completion_pending(memory: &impl SharedMemory) -> bool {
    [
        (layout::ADMIN_MIRROR, layout::ADMIN_CQ),
        (layout::IO_MIRROR, layout::IO_CQ),
    ]
    .into_iter()
    .any(|(mirror, cq)| {
        let kept = memory.load32(mirror);
        if kept & MIRROR_VALID == 0 {
            return false;
        }
        let head = (kept & 0xffff) as usize;
        let phase = kept >> 16 & 1;
        memory.load32(cq + head * CQ_ENTRY + 12) >> 16 & 1 == phase
    })
}

/// What a transfer can be at most, through the buffer: 64 KiB, so 16 pages, 15 of them on a PRP list.
pub const DATA_SIZE: usize = 16 * PAGE;
/// The shared memory needed.
pub const MEMORY: usize = layout::DATA + DATA_SIZE;

mod opcode {
    pub const CREATE_SQ: u8 = 0x01;
    pub const CREATE_CQ: u8 = 0x05;
    pub const IDENTIFY: u8 = 0x06;
    pub const SET_FEATURES: u8 = 0x09;
    pub const GET_FEATURES: u8 = 0x0a;
    pub const FLUSH: u8 = 0x00;
    pub const WRITE: u8 = 0x01;
    pub const READ: u8 = 0x02;
}

const CNS_NAMESPACE: u32 = 0;
const CNS_CONTROLLER: u32 = 1;
const CNS_ACTIVE_NAMESPACES: u32 = 2;
const FEATURE_QUEUES: u32 = 0x07;
const IO_QUEUE: u16 = 1;

/// A completion's status, as the controller put it: its type and code. 0 is success.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Status(pub u16);

/// A command, its sixteen double words, with the identifier left for [`Nvme`] to fill in.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct Command {
    pub opcode: u8,
    pub nsid: u32,
    pub prp1: u64,
    pub prp2: u64,
    pub cdw10: u32,
    pub cdw11: u32,
    pub cdw12: u32,
}

impl Command {
    fn words(&self, cid: u16) -> [u32; 16] {
        let mut words = [0; 16];
        words[0] = u32::from(self.opcode) | u32::from(cid) << 16;
        words[1] = self.nsid;
        words[6] = self.prp1 as u32;
        words[7] = (self.prp1 >> 32) as u32;
        words[8] = self.prp2 as u32;
        words[9] = (self.prp2 >> 32) as u32;
        words[10] = self.cdw10;
        words[11] = self.cdw11;
        words[12] = self.cdw12;
        words
    }
}

/// What PRP1 and PRP2 are for `length` bytes at `address`, with `list` the address of a page for a PRP list,
/// and how many entries go on it: the pages after the first, from the first page boundary on.
///
/// A transfer within one page has PRP1 alone. One that ends in the page after has PRP2 that page. Anything
/// longer has PRP2 the list, whose entries are every page but the first; this has one list page, so at most
/// 512 of them.
pub fn prps(address: u64, length: usize, list: u64) -> Result<(u64, u64, usize), StorageError> {
    if length == 0 || !address.is_multiple_of(4) {
        return Err(StorageError::Misaligned);
    }
    let page = PAGE as u64;
    let first = page - address % page;
    if length as u64 <= first {
        return Ok((address, 0, 0));
    }
    let rest = (length as u64 - first).div_ceil(page) as usize;
    if rest == 1 {
        return Ok((address, address - address % page + page, 0));
    }
    if rest > PAGE / 8 {
        return Err(StorageError::OutOfRange);
    }
    Ok((address, list, rest))
}

/// The list entries for a transfer at `address`: the start of each page after the first.
pub fn prp_entry(address: u64, index: usize) -> u64 {
    let page = PAGE as u64;
    address - address % page + (index as u64 + 1) * page
}

/// A queue pair: where its entries are, how many, and how far each side's got.
#[derive(Clone, Copy, Debug)]
struct Queue {
    id: u16,
    sq: usize,
    cq: usize,
    entries: u16,
    tail: u16,
    head: u16,
    /// Where the controller last said it had read the submission queue to.
    sq_head: u16,
    /// The phase tag a new completion has, which flips each time round.
    phase: bool,
}

impl Queue {
    const fn new(id: u16, sq: usize, cq: usize, entries: u16) -> Self {
        Self {
            id,
            sq,
            cq,
            entries,
            tail: 0,
            head: 0,
            sq_head: 0,
            phase: true,
        }
    }
}

/// A namespace: its ID, size in logical blocks, and the size of one.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Namespace {
    pub id: u32,
    pub blocks: u64,
    pub block_size: u32,
}

/// What Identify Controller said.
#[derive(Clone, Copy, Debug)]
pub struct Identity {
    pub vendor: u16,
    pub serial: [u8; 20],
    pub model: [u8; 40],
    pub firmware: [u8; 8],
    /// How many namespaces it could have.
    pub namespaces: u32,
    /// The most a transfer can be, in bytes, or 0 for no limit.
    pub max_transfer: usize,
    pub version: u32,
}

/// A controller, started or not.
pub struct Nvme<R: Regs, M: SharedMemory> {
    regs: R,
    memory: M,
    stride: usize,
    admin: Queue,
    io: Queue,
    next_cid: u16,
    identity: Option<Identity>,
    namespaces: [Namespace; MAX_NAMESPACES],
    namespace_count: usize,
    /// The largest transfer, in bytes, by the buffer and the controller's own limit.
    transfer: usize,
    /// Completions passed over, for commands already given up on.
    stale: u32,
    /// A command given up on, which still owns the data buffer: its queue, I/O or not, and identifier.
    given_up: Option<(bool, u16)>,
}

impl<R: Regs, M: SharedMemory> Nvme<R, M> {
    /// Takes the controller and its memory, which must be at least [`MEMORY`] bytes and page-aligned, with an
    /// I/O queue of `io_entries`, from 2 to [`MAX_IO_ENTRIES`].
    pub fn new(regs: R, memory: M, io_entries: usize) -> Result<Self, StorageError> {
        if memory.size() < MEMORY
            || !memory.base().is_multiple_of(PAGE as u64)
            || !(2..=MAX_IO_ENTRIES).contains(&io_entries)
        {
            return Err(StorageError::Unsupported);
        }
        Ok(Self {
            regs,
            memory,
            stride: 4,
            admin: Queue::new(0, layout::ADMIN_SQ, layout::ADMIN_CQ, ADMIN_ENTRIES as u16),
            io: Queue::new(IO_QUEUE, layout::IO_SQ, layout::IO_CQ, io_entries as u16),
            next_cid: 0,
            identity: None,
            namespaces: [Namespace::default(); MAX_NAMESPACES],
            namespace_count: 0,
            transfer: DATA_SIZE,
            stale: 0,
            given_up: None,
        })
    }

    fn cap(&mut self) -> u64 {
        u64::from(self.regs.read(reg::CAP + 4)) << 32 | u64::from(self.regs.read(reg::CAP))
    }

    fn write64(&mut self, offset: usize, value: u64) {
        self.regs.write(offset, value as u32);
        self.regs.write(offset + 4, (value >> 32) as u32);
    }

    fn wait_ready(&mut self, ready: bool, wait: &mut dyn Wait) -> Result<(), StorageError> {
        loop {
            let status = self.regs.read(reg::CSTS);
            if status & CSTS_FATAL != 0 && ready {
                return Err(StorageError::Device);
            }
            if (status & CSTS_READY != 0) == ready {
                return Ok(());
            }
            if !wait.wait() {
                return Err(StorageError::Timeout);
            }
        }
    }

    /// Resets it, gives it its admin queue, and enables it; then finds out what it is, makes the I/O queue
    /// pair, and finds its namespaces. The I/O completion queue interrupts at vector 0 if `interrupts`.
    /// `wait` says whether to go on waiting, each time something hasn't happened yet.
    pub fn start(&mut self, interrupts: bool, max_namespaces: usize, wait: &mut dyn Wait) -> Result<(), StorageError> {
        let cap = self.cap();
        // Pages of 4 KiB have to be allowed, and the NVM command set.
        if cap >> 48 & 0xf != 0 || cap >> 37 & 1 == 0 {
            return Err(StorageError::Unsupported);
        }
        let most = (cap & 0xffff) as usize + 1;
        if most < usize::from(self.io.entries) || most < ADMIN_ENTRIES {
            return Err(StorageError::Unsupported);
        }
        self.stride = 4 << (cap >> 32 & 0xf);
        if self.regs.read(reg::CC) & CC_ENABLE != 0 {
            self.regs.write(reg::CC, 0);
        }
        wait.begin();
        self.wait_ready(false, wait)?;
        // A reset takes back whatever was given up on.
        self.given_up = None;
        self.admin = Queue::new(0, layout::ADMIN_SQ, layout::ADMIN_CQ, ADMIN_ENTRIES as u16);
        self.io = Queue::new(IO_QUEUE, layout::IO_SQ, layout::IO_CQ, self.io.entries);
        // A completion queue starts with every phase tag 0, as the first time round they're written with 1.
        for at in (0..PAGE).step_by(4) {
            self.memory.store32(layout::ADMIN_CQ + at, 0);
            self.memory.store32(layout::IO_CQ + at, 0);
        }
        self.mirror(false);
        self.mirror(true);
        let entries = ADMIN_ENTRIES as u32 - 1;
        self.regs.write(reg::AQA, entries << 16 | entries);
        let base = self.memory.base();
        self.write64(reg::ASQ, base + layout::ADMIN_SQ as u64);
        self.write64(reg::ACQ, base + layout::ADMIN_CQ as u64);
        self.memory.barrier();
        self.regs.write(reg::CC, CC_ENTRY_SIZES | CC_ENABLE);
        wait.begin();
        self.wait_ready(true, wait)?;

        let identity = self.identify_controller(wait)?;
        let page_limit = if identity.max_transfer == 0 {
            DATA_SIZE
        } else {
            identity.max_transfer
        };
        self.transfer = page_limit.min(DATA_SIZE);
        self.identity = Some(identity);

        let pairs = u32::from(IO_QUEUE) - 1;
        self.admin_command(
            Command {
                opcode: opcode::SET_FEATURES,
                cdw10: FEATURE_QUEUES,
                cdw11: pairs << 16 | pairs,
                ..Command::default()
            },
            wait,
        )?;
        let size = u32::from(self.io.entries) - 1;
        let vector_enabled = if interrupts { 1 << 1 } else { 0 };
        self.admin_command(
            Command {
                opcode: opcode::CREATE_CQ,
                prp1: base + layout::IO_CQ as u64,
                cdw10: size << 16 | u32::from(IO_QUEUE),
                // Physically contiguous, and vector 0 if interrupting.
                cdw11: 1 | vector_enabled,
                ..Command::default()
            },
            wait,
        )?;
        self.admin_command(
            Command {
                opcode: opcode::CREATE_SQ,
                prp1: base + layout::IO_SQ as u64,
                cdw10: size << 16 | u32::from(IO_QUEUE),
                cdw11: u32::from(IO_QUEUE) << 16 | 1,
                ..Command::default()
            },
            wait,
        )?;
        self.find_namespaces(max_namespaces.min(MAX_NAMESPACES), wait)
    }

    fn identify(&mut self, cns: u32, nsid: u32, wait: &mut dyn Wait) -> Result<(), StorageError> {
        self.admin_command(
            Command {
                opcode: opcode::IDENTIFY,
                nsid,
                prp1: self.memory.base() + layout::IDENTIFY as u64,
                cdw10: cns,
                ..Command::default()
            },
            wait,
        )
        .map(|_| ())
    }

    fn identify_controller(&mut self, wait: &mut dyn Wait) -> Result<Identity, StorageError> {
        self.identify(CNS_CONTROLLER, 0, wait)?;
        let mut page = [0u8; 528];
        self.memory.read(layout::IDENTIFY, &mut page);
        let mut identity = Identity {
            vendor: u16::from_le_bytes([page[0], page[1]]),
            serial: [0; 20],
            model: [0; 40],
            firmware: [0; 8],
            namespaces: u32::from_le_bytes([page[516], page[517], page[518], page[519]]),
            max_transfer: 0,
            version: self.regs.read(reg::VS),
        };
        identity.serial.copy_from_slice(&page[4..24]);
        identity.model.copy_from_slice(&page[24..64]);
        identity.firmware.copy_from_slice(&page[64..72]);
        let mdts = page[77];
        if mdts != 0 {
            // In units of the smallest page, which is 4 KiB as MPSMIN was checked to be.
            identity.max_transfer = PAGE << mdts.min(20);
        }
        Ok(identity)
    }

    fn find_namespaces(&mut self, most: usize, wait: &mut dyn Wait) -> Result<(), StorageError> {
        self.identify(CNS_ACTIVE_NAMESPACES, 0, wait)?;
        let mut ids = [0u32; MAX_NAMESPACES];
        for (index, id) in ids.iter_mut().enumerate().take(most) {
            *id = self.memory.load32(layout::IDENTIFY + 4 * index);
        }
        self.namespace_count = 0;
        for id in ids.into_iter().take(most).take_while(|id| *id != 0) {
            self.identify(CNS_NAMESPACE, id, wait)?;
            let at = layout::IDENTIFY;
            let blocks = u64::from(self.memory.load32(at)) | u64::from(self.memory.load32(at + 4)) << 32;
            let formats = self.memory.load32(at + 24);
            let format = (formats >> 16 & 0xf) as usize;
            let lbaf = self.memory.load32(at + 128 + 4 * format);
            let shift = lbaf >> 16 & 0xff;
            self.namespaces[self.namespace_count] = Namespace {
                id,
                blocks,
                block_size: if (9..=31).contains(&shift) { 1 << shift } else { 0 },
            };
            self.namespace_count += 1;
        }
        Ok(())
    }

    pub fn identity(&self) -> Option<Identity> {
        self.identity
    }

    /// The active namespaces, in the order the controller listed them.
    pub fn namespaces(&self) -> &[Namespace] {
        &self.namespaces[..self.namespace_count]
    }

    pub fn namespace(&self, id: u32) -> Option<Namespace> {
        self.namespaces().iter().copied().find(|namespace| namespace.id == id)
    }

    /// The largest transfer each command makes.
    pub fn max_transfer(&self) -> usize {
        self.transfer
    }

    /// Completions passed over as being for commands already given up on.
    pub fn stale(&self) -> u32 {
        self.stale
    }

    /// Keeps a completion queue's head and phase where an interrupt handler can see them.
    fn mirror(&mut self, io: bool) {
        let queue = if io { self.io } else { self.admin };
        let at = if io { layout::IO_MIRROR } else { layout::ADMIN_MIRROR };
        self.memory
            .store32(at, MIRROR_VALID | u32::from(queue.phase) << 16 | u32::from(queue.head));
    }

    fn doorbell(&mut self, queue: u16, completion: bool, value: u16) {
        let index = 2 * usize::from(queue) + usize::from(completion);
        self.regs.write(reg::DOORBELLS + index * self.stride, u32::from(value));
    }

    fn submit(&mut self, io: bool, command: Command) -> Result<u16, StorageError> {
        let mut queue = if io { self.io } else { self.admin };
        let next = (queue.tail + 1) % queue.entries;
        if next == queue.sq_head {
            return Err(StorageError::Busy);
        }
        let cid = self.next_cid;
        self.next_cid = self.next_cid.wrapping_add(1);
        let at = queue.sq + usize::from(queue.tail) * SQ_ENTRY;
        for (index, word) in command.words(cid).iter().enumerate() {
            self.memory.store32(at + 4 * index, *word);
        }
        queue.tail = next;
        self.memory.barrier();
        self.doorbell(queue.id, false, queue.tail);
        if io {
            self.io = queue;
        } else {
            self.admin = queue;
        }
        Ok(cid)
    }

    /// Waits for the completion of `cid`, passing over any for commands given up on before it.
    fn complete(&mut self, io: bool, cid: u16, wait: &mut dyn Wait) -> Result<u32, StorageError> {
        loop {
            let mut queue = if io { self.io } else { self.admin };
            let at = queue.cq + usize::from(queue.head) * CQ_ENTRY;
            let last = self.memory.load32(at + 12);
            if (last >> 16 & 1 != 0) != queue.phase {
                if !wait.wait() {
                    return Err(StorageError::Timeout);
                }
                continue;
            }
            self.memory.barrier();
            let result = self.memory.load32(at);
            queue.sq_head = self.memory.load32(at + 8) as u16 % queue.entries;
            queue.head += 1;
            if queue.head == queue.entries {
                queue.head = 0;
                queue.phase = !queue.phase;
            }
            self.doorbell(queue.id, true, queue.head);
            if io {
                self.io = queue;
            } else {
                self.admin = queue;
            }
            self.mirror(io);
            if last as u16 != cid {
                self.stale += 1;
                continue;
            }
            let status = (last >> 17) as u16 & 0x7ff;
            return if status == 0 {
                Ok(result)
            } else {
                Err(StorageError::Device)
            };
        }
    }

    /// Sends a command and waits for it, with a time of its own, once anything given up on has completed.
    fn command(&mut self, io: bool, command: Command, wait: &mut dyn Wait) -> Result<u32, StorageError> {
        self.settle(wait)?;
        wait.begin();
        let cid = self.submit(io, command)?;
        let result = self.complete(io, cid, wait);
        if result == Err(StorageError::Timeout) {
            self.given_up = Some((io, cid));
        }
        result
    }

    /// Waits for a command given up on to complete, as until it has, the data buffer and the PRP list are
    /// still its: a late read would land on the next write's data. If it still doesn't come, nothing's sent.
    fn settle(&mut self, wait: &mut dyn Wait) -> Result<(), StorageError> {
        if let Some((io, cid)) = self.given_up {
            wait.begin();
            match self.complete(io, cid, wait) {
                Err(StorageError::Timeout) => return Err(StorageError::Timeout),
                // Its own result is no one's now.
                _ => self.given_up = None,
            }
        }
        Ok(())
    }

    fn admin_command(&mut self, command: Command, wait: &mut dyn Wait) -> Result<u32, StorageError> {
        self.command(false, command, wait)
    }

    fn io_command(&mut self, command: Command, wait: &mut dyn Wait) -> Result<u32, StorageError> {
        self.command(true, command, wait)
    }

    /// Whether a command given up on still holds things up.
    pub fn waiting_on_given_up(&self) -> bool {
        self.given_up.is_some()
    }

    /// How many I/O queue pairs the controller has given, by Get Features: an admin command that changes
    /// nothing, as a way round the admin queue.
    pub fn queue_pairs(&mut self, wait: &mut dyn Wait) -> Result<(u16, u16), StorageError> {
        let answer = self.admin_command(
            Command {
                opcode: opcode::GET_FEATURES,
                cdw10: FEATURE_QUEUES,
                ..Command::default()
            },
            wait,
        )?;
        Ok((answer as u16 + 1, (answer >> 16) as u16 + 1))
    }

    fn usable(&self, nsid: u32, block: u64, length: usize) -> Result<Namespace, StorageError> {
        let namespace = self.namespace(nsid).ok_or(StorageError::NoDevice)?;
        if namespace.block_size as usize != SECTOR_SIZE {
            return Err(StorageError::Unsupported);
        }
        super::check_sectors(block, length, namespace.blocks)?;
        Ok(namespace)
    }

    /// Puts the PRPs for `length` bytes of the buffer in a command, with a list if it needs one.
    fn data_command(&mut self, opcode: u8, nsid: u32, block: u64, length: usize) -> Result<Command, StorageError> {
        let address = self.memory.base() + layout::DATA as u64;
        let list = self.memory.base() + layout::PRP_LIST as u64;
        let (prp1, prp2, entries) = prps(address, length, list)?;
        for index in 0..entries {
            let entry = prp_entry(address, index);
            self.memory.store32(layout::PRP_LIST + 8 * index, entry as u32);
            self.memory
                .store32(layout::PRP_LIST + 8 * index + 4, (entry >> 32) as u32);
        }
        let blocks = (length / SECTOR_SIZE) as u32;
        Ok(Command {
            opcode,
            nsid,
            prp1,
            prp2,
            cdw10: block as u32,
            cdw11: (block >> 32) as u32,
            cdw12: blocks - 1,
        })
    }

    /// Reads whole blocks of a namespace of 512-byte blocks.
    pub fn read(&mut self, nsid: u32, block: u64, buffer: &mut [u8], wait: &mut dyn Wait) -> Result<(), StorageError> {
        self.usable(nsid, block, buffer.len())?;
        let step = self.transfer;
        for (index, piece) in buffer.chunks_mut(step).enumerate() {
            let at = block + (index * step / SECTOR_SIZE) as u64;
            // Not a word of the PRP list touched while a command given up on might still read it.
            self.settle(wait)?;
            let command = self.data_command(opcode::READ, nsid, at, piece.len())?;
            self.io_command(command, wait)?;
            self.memory.read(layout::DATA, piece);
        }
        Ok(())
    }

    /// Writes whole blocks.
    pub fn write(&mut self, nsid: u32, block: u64, data: &[u8], wait: &mut dyn Wait) -> Result<(), StorageError> {
        self.usable(nsid, block, data.len())?;
        let step = self.transfer;
        for (index, piece) in data.chunks(step).enumerate() {
            let at = block + (index * step / SECTOR_SIZE) as u64;
            // Nor the data buffer, which a late read would overwrite.
            self.settle(wait)?;
            self.memory.write(layout::DATA, piece);
            let command = self.data_command(opcode::WRITE, nsid, at, piece.len())?;
            self.io_command(command, wait)?;
        }
        Ok(())
    }

    /// Has what's been written reach the medium.
    pub fn flush(&mut self, nsid: u32, wait: &mut dyn Wait) -> Result<(), StorageError> {
        self.namespace(nsid).ok_or(StorageError::NoDevice)?;
        self.io_command(
            Command {
                opcode: opcode::FLUSH,
                nsid,
                ..Command::default()
            },
            wait,
        )
        .map(|_| ())
    }

    /// The controller's registers, for an interrupt's mask.
    pub fn regs(&mut self) -> &mut R {
        &mut self.regs
    }
}

#[cfg(test)]
#[path = "nvme_tests.rs"]
mod tests;
