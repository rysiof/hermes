//! NVMe against a model of a controller written from the specification, which follows the queues by their
//! doorbells and phase tags, walks PRPs and PRP lists as a controller does and refuses any that break the
//! rules, keeps namespaces of 512- and 4096-byte blocks, and can be told to be slow to get ready, to fail, or
//! to hold a completion back until after it's been given up on: what QEMU's `nvme` never does.

use super::*;
use std::cell::RefCell;
use std::rc::Rc;
use std::vec;
use std::vec::Vec;

const BASE: u64 = 0x8000_0000;

#[derive(Clone, Copy, Default)]
struct Sq {
    base: u64,
    size: u16,
    head: u16,
    cq: u16,
}

#[derive(Clone, Copy, Default)]
struct Cq {
    base: u64,
    size: u16,
    tail: u16,
    head: u16,
    phase: bool,
    interrupts: bool,
}

struct Ns {
    id: u32,
    block_size: usize,
    bytes: Vec<u8>,
}

struct Model {
    memory: Vec<u8>,
    stride_shift: u32,
    mdts: u8,
    cc: u32,
    csts: u32,
    aqa: u32,
    asq: u64,
    acq: u64,
    intms: u32,
    sqs: [Option<Sq>; 4],
    cqs: [Option<Cq>; 4],
    namespaces: Vec<Ns>,
    /// Reads of CSTS before it says it's ready, and whether it never will.
    ready_after: u32,
    never_ready: bool,
    fatal: bool,
    /// Whether the next I/O command is held back, transfer and completion, until the next doorbell or
    /// `hold_polls` looks at the memory, whichever's first; and how many looks every I/O command takes.
    hold_next: bool,
    hold_polls: u32,
    delay_polls: u32,
    /// Commands not yet done: their queue, words, looks left, and whether a doorbell finishes them first.
    late: Vec<(u16, Vec<u32>, u32, bool)>,
    /// Whether the memory's been written since the last barrier, which a doorbell mustn't follow.
    dirty: bool,
    /// Whether the next I/O command fails.
    fail_next: bool,
    interrupts: u32,
    flushes: u32,
    /// Every data command's PRP1 and PRP2, and how many list entries it took.
    transfers: Vec<(u64, u64, usize)>,
}

impl Model {
    fn new() -> Self {
        Self {
            memory: vec![0; MEMORY],
            stride_shift: 0,
            mdts: 7,
            cc: 0,
            csts: 0,
            aqa: 0,
            asq: 0,
            acq: 0,
            intms: 0,
            sqs: [None; 4],
            cqs: [None; 4],
            namespaces: vec![
                Ns {
                    id: 1,
                    block_size: 512,
                    bytes: vec![0; 4096 * 512],
                },
                Ns {
                    id: 3,
                    block_size: 4096,
                    bytes: vec![0; 64 * 4096],
                },
            ],
            ready_after: 3,
            never_ready: false,
            fatal: false,
            hold_next: false,
            hold_polls: 80,
            delay_polls: 0,
            late: Vec::new(),
            dirty: false,
            fail_next: false,
            interrupts: 0,
            flushes: 0,
            transfers: Vec::new(),
        }
    }

    fn at(&self, address: u64, length: usize) -> usize {
        let offset = address.checked_sub(BASE).expect("below the shared memory") as usize;
        assert!(
            offset + length <= self.memory.len(),
            "{address:#x} past the shared memory"
        );
        offset
    }

    fn word(&self, address: u64) -> u32 {
        let at = self.at(address, 4);
        u32::from_le_bytes(self.memory[at..at + 4].try_into().unwrap())
    }

    fn qword(&self, address: u64) -> u64 {
        u64::from(self.word(address)) | u64::from(self.word(address + 4)) << 32
    }

    fn put(&mut self, address: u64, value: u32) {
        let at = self.at(address, 4);
        self.memory[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }

    /// The pages a transfer is in, as a controller finds them from PRP1 and PRP2, refusing anything the
    /// specification doesn't allow.
    fn pages(&mut self, prp1: u64, prp2: u64, length: usize) -> Vec<(u64, usize)> {
        let page = PAGE as u64;
        assert_eq!(prp1 % 4, 0, "PRP1 has to be dword aligned");
        let first = (page - prp1 % page).min(length as u64) as usize;
        let mut pieces = vec![(prp1, first)];
        let mut left = length - first;
        let mut entries = 0;
        if left > PAGE {
            assert_eq!(prp2 % 8, 0, "a PRP list is qword aligned");
            let mut entry = prp2;
            while left > 0 {
                let address = self.qword(entry);
                assert_eq!(
                    address % page,
                    0,
                    "a PRP list entry {entries} isn't a page: {address:#x}"
                );
                assert!(address != 0);
                pieces.push((address, left.min(PAGE)));
                left -= left.min(PAGE);
                entry += 8;
                entries += 1;
            }
        } else if left > 0 {
            assert_eq!(prp2 % page, 0, "PRP2 is a page when it's data: {prp2:#x}");
            pieces.push((prp2, left));
        }
        self.transfers.push((prp1, prp2, entries));
        pieces
    }

    fn complete(&mut self, sq: u16, words: [u32; 4]) {
        let cq_id = self.sqs[sq as usize].unwrap().cq;
        let mut cq = self.cqs[cq_id as usize].expect("a completion queue");
        assert!(
            (cq.tail + 1) % cq.size != cq.head,
            "completion queue {cq_id} overflows: its head isn't moved"
        );
        let at = cq.base + u64::from(cq.tail) * 16;
        self.put(at, words[0]);
        self.put(at + 4, 0);
        self.put(
            at + 8,
            u32::from(self.sqs[sq as usize].unwrap().head) | u32::from(sq) << 16,
        );
        self.put(at + 12, words[3] | u32::from(cq.phase) << 16);
        cq.tail += 1;
        if cq.tail == cq.size {
            cq.tail = 0;
            cq.phase = !cq.phase;
        }
        if cq.interrupts && self.intms & 1 == 0 {
            self.interrupts += 1;
        }
        self.cqs[cq_id as usize] = Some(cq);
    }

    /// Does a command: what it moves, and its completion.
    fn execute(&mut self, sq_id: u16, words: &[u32]) {
        let (result, status) = if sq_id == 0 { self.admin(words) } else { self.io(words) };
        self.complete(sq_id, [result, 0, 0, words[0] >> 16 | u32::from(status) << 17]);
    }

    /// The memory's been looked at: commands that take time get closer to done.
    fn look(&mut self) {
        for entry in &mut self.late {
            entry.2 = entry.2.saturating_sub(1);
        }
        while let Some(index) = self.late.iter().position(|entry| entry.2 == 0) {
            let (sq, words, _, _) = self.late.remove(index);
            self.execute(sq, &words);
        }
    }

    fn run(&mut self, sq_id: u16, tail: u16) {
        assert!(!self.dirty, "a doorbell rung before a barrier");
        while let Some(index) = self.late.iter().position(|entry| entry.3) {
            let (sq, words, _, _) = self.late.remove(index);
            self.execute(sq, &words);
        }
        let mut sq = self.sqs[sq_id as usize].expect("a submission queue");
        assert!(tail < sq.size, "doorbell past the queue's end");
        while sq.head != tail {
            let at = sq.base + u64::from(sq.head) * 64;
            let words: Vec<u32> = (0..16).map(|index| self.word(at + 4 * index)).collect();
            sq.head = (sq.head + 1) % sq.size;
            self.sqs[sq_id as usize] = Some(sq);
            if sq_id != 0 && core::mem::take(&mut self.hold_next) {
                self.late.push((sq_id, words, self.hold_polls, true));
            } else if sq_id != 0 && self.delay_polls > 0 {
                self.late.push((sq_id, words, self.delay_polls, false));
            } else {
                self.execute(sq_id, &words);
            }
        }
    }

    fn admin(&mut self, words: &[u32]) -> (u32, u16) {
        let prp1 = u64::from(words[6]) | u64::from(words[7]) << 32;
        match words[0] as u8 {
            0x06 => {
                let mut page = vec![0u8; PAGE];
                match words[10] & 0xff {
                    1 => {
                        page[0..2].copy_from_slice(&0x1b36u16.to_le_bytes());
                        page[4..24].copy_from_slice(b"MODEL-SERIAL        ");
                        page[24..33].copy_from_slice(b"the model");
                        page[77] = self.mdts;
                        page[516..520].copy_from_slice(&256u32.to_le_bytes());
                    }
                    2 => {
                        let after = words[1];
                        let ids: Vec<u32> = self
                            .namespaces
                            .iter()
                            .map(|ns| ns.id)
                            .filter(|id| *id > after)
                            .collect();
                        for (index, id) in ids.iter().enumerate() {
                            page[4 * index..4 * index + 4].copy_from_slice(&id.to_le_bytes());
                        }
                    }
                    0 => {
                        let Some(ns) = self.namespaces.iter().find(|ns| ns.id == words[1]) else {
                            return (0, 0x0b);
                        };
                        let blocks = (ns.bytes.len() / ns.block_size) as u64;
                        page[0..8].copy_from_slice(&blocks.to_le_bytes());
                        page[8..16].copy_from_slice(&blocks.to_le_bytes());
                        // Two formats, and the namespace in the second.
                        page[25] = 1;
                        page[26] = 1;
                        page[128 + 2] = 12;
                        page[132 + 2] = ns.block_size.trailing_zeros() as u8;
                    }
                    _ => return (0, 0x02),
                }
                let at = self.at(prp1, PAGE);
                self.memory[at..at + PAGE].copy_from_slice(&page);
                (0, 0)
            }
            0x09 | 0x0a => {
                assert_eq!(words[10] & 0xff, 0x07, "only the number of queues");
                (63 << 16 | 63, 0)
            }
            0x05 => {
                let id = words[10] as u16;
                assert!(id != 0 && self.cqs[id as usize].is_none());
                assert_eq!(words[11] & 1, 1, "physically contiguous");
                assert_eq!(prp1 % PAGE as u64, 0);
                self.cqs[id as usize] = Some(Cq {
                    base: prp1,
                    size: (words[10] >> 16) as u16 + 1,
                    phase: true,
                    interrupts: words[11] & 2 != 0,
                    ..Cq::default()
                });
                (0, 0)
            }
            0x01 => {
                let id = words[10] as u16;
                let cq = (words[11] >> 16) as u16;
                assert!(self.cqs[cq as usize].is_some(), "its completion queue comes first");
                self.sqs[id as usize] = Some(Sq {
                    base: prp1,
                    size: (words[10] >> 16) as u16 + 1,
                    head: 0,
                    cq,
                });
                (0, 0)
            }
            _ => (0, 0x01),
        }
    }

    fn io(&mut self, words: &[u32]) -> (u32, u16) {
        if core::mem::take(&mut self.fail_next) {
            // A write fault, media and data integrity's.
            return (0, 2 << 8 | 0x80);
        }
        let Some(index) = self.namespaces.iter().position(|ns| ns.id == words[1]) else {
            return (0, 0x0b);
        };
        let opcode = words[0] as u8;
        if opcode == 0x00 {
            self.flushes += 1;
            return (0, 0);
        }
        let block = u64::from(words[10]) | u64::from(words[11]) << 32;
        let count = (words[12] & 0xffff) as usize + 1;
        let size = self.namespaces[index].block_size;
        let length = count * size;
        if (block as usize + count) * size > self.namespaces[index].bytes.len() {
            return (0, 0x80);
        }
        let max = PAGE << self.mdts;
        assert!(length <= max, "more than MDTS allows");
        let prp1 = u64::from(words[6]) | u64::from(words[7]) << 32;
        let prp2 = u64::from(words[8]) | u64::from(words[9]) << 32;
        let mut offset = block as usize * size;
        for (address, piece) in self.pages(prp1, prp2, length) {
            let at = self.at(address, piece);
            match opcode {
                0x01 => {
                    let data = self.memory[at..at + piece].to_vec();
                    self.namespaces[index].bytes[offset..offset + piece].copy_from_slice(&data);
                }
                0x02 => {
                    let data = self.namespaces[index].bytes[offset..offset + piece].to_vec();
                    self.memory[at..at + piece].copy_from_slice(&data);
                }
                _ => return (0, 0x01),
            }
            offset += piece;
        }
        (0, 0)
    }
}

#[derive(Clone)]
struct Handle(Rc<RefCell<Model>>);

impl Regs for Handle {
    fn read(&mut self, offset: usize) -> u32 {
        let mut model = self.0.borrow_mut();
        match offset {
            // MQES 2047, contiguous queues required, a timeout, the NVM command set, pages from 4 KiB.
            reg::CAP => 2047 | 1 << 16 | 20 << 24,
            0x04 => model.stride_shift | 1 << 5,
            reg::VS => 0x0001_0400,
            reg::CC => model.cc,
            reg::CSTS => {
                if model.cc & 1 != 0 && model.csts & 1 == 0 && !model.never_ready {
                    if model.ready_after == 0 {
                        model.csts |= 1;
                    } else {
                        model.ready_after -= 1;
                    }
                }
                model.csts | if model.fatal { 2 } else { 0 }
            }
            reg::INTMS | reg::INTMC => model.intms,
            _ => panic!("read of {offset:#x}"),
        }
    }

    fn write(&mut self, offset: usize, value: u32) {
        let mut model = self.0.borrow_mut();
        let stride = 4usize << model.stride_shift;
        match offset {
            reg::CC => {
                if value & 1 != 0 && model.cc & 1 == 0 {
                    assert_eq!(value >> 16 & 0xf, 6, "64-byte submission entries");
                    assert_eq!(value >> 20 & 0xf, 4, "16-byte completion entries");
                    assert_eq!(value >> 7 & 0xf, 0, "4 KiB pages");
                    let (aqa, asq, acq) = (model.aqa, model.asq, model.acq);
                    assert!(asq != 0 && acq != 0, "admin queues set before enabling");
                    model.sqs = [None; 4];
                    model.cqs = [None; 4];
                    model.cqs[0] = Some(Cq {
                        base: acq,
                        size: (aqa >> 16 & 0xfff) as u16 + 1,
                        phase: true,
                        ..Cq::default()
                    });
                    model.sqs[0] = Some(Sq {
                        base: asq,
                        size: (aqa & 0xfff) as u16 + 1,
                        head: 0,
                        cq: 0,
                    });
                }
                if value & 1 == 0 {
                    model.csts = 0;
                }
                model.cc = value;
            }
            reg::AQA => model.aqa = value,
            reg::ASQ => model.asq = model.asq & !0xffff_ffff | u64::from(value),
            0x2c => model.asq = model.asq & 0xffff_ffff | u64::from(value) << 32,
            reg::ACQ => model.acq = model.acq & !0xffff_ffff | u64::from(value),
            0x34 => model.acq = model.acq & 0xffff_ffff | u64::from(value) << 32,
            reg::INTMS => model.intms |= value,
            reg::INTMC => model.intms &= !value,
            _ if offset >= reg::DOORBELLS => {
                let index = offset - reg::DOORBELLS;
                assert_eq!(index % stride, 0, "a doorbell between doorbells");
                let index = index / stride;
                let queue = (index / 2) as u16;
                if index.is_multiple_of(2) {
                    drop(model);
                    self.0.borrow_mut().run(queue, value as u16);
                } else {
                    let mut cq = model.cqs[queue as usize].expect("a completion queue");
                    assert!((value as u16) < cq.size, "head past the queue's end");
                    cq.head = value as u16;
                    model.cqs[queue as usize] = Some(cq);
                }
            }
            _ => panic!("write of {offset:#x}"),
        }
    }
}

impl SharedMemory for Handle {
    fn base(&self) -> u64 {
        BASE
    }

    fn size(&self) -> usize {
        self.0.borrow().memory.len()
    }

    fn load16(&self, offset: usize) -> u16 {
        self.0.borrow_mut().look();
        let model = self.0.borrow();
        u16::from_le_bytes(model.memory[offset..offset + 2].try_into().unwrap())
    }

    fn load32(&self, offset: usize) -> u32 {
        self.0.borrow_mut().look();
        let model = self.0.borrow();
        u32::from_le_bytes(model.memory[offset..offset + 4].try_into().unwrap())
    }

    fn store16(&mut self, offset: usize, value: u16) {
        self.0.borrow_mut().dirty = true;
        self.0.borrow_mut().memory[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
    }

    fn store32(&mut self, offset: usize, value: u32) {
        self.0.borrow_mut().dirty = true;
        self.0.borrow_mut().memory[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }

    fn read(&self, offset: usize, out: &mut [u8]) {
        out.copy_from_slice(&self.0.borrow().memory[offset..offset + out.len()]);
    }

    fn write(&mut self, offset: usize, data: &[u8]) {
        self.0.borrow_mut().dirty = true;
        self.0.borrow_mut().memory[offset..offset + data.len()].copy_from_slice(data);
    }

    fn barrier(&self) {
        self.0.borrow_mut().dirty = false;
    }
}

/// Gives each command this many looks, which a model that answers at once never needs.
struct Patient {
    each: u32,
    left: u32,
    begun: u32,
}

impl Wait for Patient {
    fn begin(&mut self) {
        self.left = self.each;
        self.begun += 1;
    }

    fn wait(&mut self) -> bool {
        self.left = self.left.saturating_sub(1);
        self.left > 0
    }
}

fn patient() -> Patient {
    Patient {
        each: 50,
        left: 50,
        begun: 0,
    }
}

fn started(model: Model, io_entries: usize) -> (Nvme<Handle, Handle>, Rc<RefCell<Model>>) {
    let shared = Rc::new(RefCell::new(model));
    let handle = Handle(shared.clone());
    let mut nvme = Nvme::new(handle.clone(), handle, io_entries).unwrap();
    nvme.start(true, MAX_NAMESPACES, &mut patient()).unwrap();
    (nvme, shared)
}

fn pattern(seed: u32, bytes: usize) -> Vec<u8> {
    (0..bytes as u32)
        .map(|i| i.wrapping_mul(2_654_435_761).wrapping_add(seed).to_le_bytes()[3])
        .collect()
}

#[test]
fn a_transfer_in_one_page_has_prp1_alone() {
    assert_eq!(prps(0x10_0000, 4096, 0x9000), Ok((0x10_0000, 0, 0)));
    assert_eq!(prps(0x10_0000, 512, 0x9000), Ok((0x10_0000, 0, 0)));
    assert_eq!(prps(0x10_0e00, 512, 0x9000), Ok((0x10_0e00, 0, 0)));
}

#[test]
fn a_transfer_into_the_next_page_has_it_as_prp2() {
    assert_eq!(prps(0x10_0000, 8192, 0x9000), Ok((0x10_0000, 0x10_1000, 0)));
    assert_eq!(prps(0x10_0e00, 1024, 0x9000), Ok((0x10_0e00, 0x10_1000, 0)));
    // Two pages from an offset reach into a third, so it's a list.
    assert_eq!(prps(0x10_0200, 8192, 0x9000), Ok((0x10_0200, 0x9000, 2)));
}

#[test]
fn a_longer_transfer_has_a_list_of_every_page_but_the_first() {
    assert_eq!(prps(0x10_0000, 8193, 0x9000), Ok((0x10_0000, 0x9000, 2)));
    assert_eq!(prps(0x10_0000, 3 * 4096, 0x9000), Ok((0x10_0000, 0x9000, 2)));
    assert_eq!(prps(0x10_0000, 16 * 4096, 0x9000), Ok((0x10_0000, 0x9000, 15)));
    assert_eq!(prp_entry(0x10_0200, 0), 0x10_1000);
    assert_eq!(prp_entry(0x10_0200, 14), 0x10_f000);
    assert_eq!(prps(0x10_0000, 513 * 4096, 0x9000), Ok((0x10_0000, 0x9000, 512)));
    assert_eq!(prps(0x10_0000, 514 * 4096, 0x9000), Err(StorageError::OutOfRange));
    assert_eq!(prps(0x10_0002, 512, 0x9000), Err(StorageError::Misaligned));
    assert_eq!(prps(0x10_0000, 0, 0x9000), Err(StorageError::Misaligned));
}

#[test]
fn it_starts_and_says_what_it_is_and_has() {
    let (nvme, model) = started(Model::new(), 8);
    let identity = nvme.identity().unwrap();
    assert_eq!(identity.vendor, 0x1b36);
    assert_eq!(&identity.serial[..12], b"MODEL-SERIAL");
    assert_eq!(&identity.model[..9], b"the model");
    assert_eq!(identity.max_transfer, 4096 << 7);
    assert_eq!(identity.version, 0x0001_0400);
    assert_eq!(
        nvme.namespaces(),
        &[
            Namespace {
                id: 1,
                blocks: 4096,
                block_size: 512
            },
            Namespace {
                id: 3,
                blocks: 64,
                block_size: 4096
            }
        ]
    );
    assert_eq!(nvme.max_transfer(), DATA_SIZE);
    let model = model.borrow();
    assert_eq!(model.cqs[1].unwrap().size, 8);
    assert!(model.cqs[1].unwrap().interrupts);
    assert_eq!(model.sqs[1].unwrap().cq, 1);
}

#[test]
fn what_is_written_is_read_back_at_every_size_round_the_page_boundaries() {
    let (mut nvme, model) = started(Model::new(), 8);
    for sectors in [1, 7, 8, 9, 15, 16, 17, 24, 25, 127, 128, 129, 300] {
        let data = pattern(sectors as u32, sectors * SECTOR_SIZE);
        nvme.write(1, 100, &data, &mut patient()).unwrap();
        let mut back = vec![0; data.len()];
        nvme.read(1, 100, &mut back, &mut patient()).unwrap();
        assert_eq!(back, data, "{sectors} sectors");
        let at = 100 * SECTOR_SIZE;
        assert_eq!(model.borrow().namespaces[0].bytes[at..at + data.len()], data[..]);
    }
    let transfers = model.borrow().transfers.clone();
    // One page has PRP1 alone, two have PRP2 the second, and more a list.
    assert!(transfers.iter().any(|t| t.1 == 0));
    assert!(transfers.iter().any(|t| t.1 != 0 && t.2 == 0));
    assert!(transfers.iter().any(|t| t.2 == 15));
}

#[test]
fn transfers_are_no_bigger_than_the_controller_allows() {
    let mut model = Model::new();
    model.mdts = 2;
    let (mut nvme, model) = started(model, 8);
    assert_eq!(nvme.max_transfer(), 16 * 1024);
    let data = pattern(3, 100 * SECTOR_SIZE);
    nvme.write(1, 0, &data, &mut patient()).unwrap();
    let mut back = vec![0; data.len()];
    nvme.read(1, 0, &mut back, &mut patient()).unwrap();
    assert_eq!(back, data);
    assert!(model.borrow().transfers.iter().all(|t| t.2 <= 3));
}

#[test]
fn the_queues_go_round_many_times() {
    let (mut nvme, model) = started(Model::new(), 4);
    for round in 0..50u32 {
        let data = pattern(round, 2 * SECTOR_SIZE);
        nvme.write(1, u64::from(round), &data, &mut patient()).unwrap();
        let mut back = vec![0; data.len()];
        nvme.read(1, u64::from(round), &mut back, &mut patient()).unwrap();
        assert_eq!(back, data);
        nvme.flush(1, &mut patient()).unwrap();
    }
    // The admin queue's 16 entries, round more than twice.
    for _ in 0..40 {
        assert_eq!(nvme.queue_pairs(&mut patient()), Ok((64, 64)));
    }
    assert_eq!(nvme.stale(), 0);
    assert_eq!(model.borrow().flushes, 50);
}

#[test]
fn doorbells_are_as_far_apart_as_the_controller_says() {
    let mut model = Model::new();
    model.stride_shift = 2;
    let (mut nvme, _model) = started(model, 4);
    let data = pattern(9, SECTOR_SIZE);
    for _ in 0..6 {
        nvme.write(1, 7, &data, &mut patient()).unwrap();
    }
}

#[test]
fn a_command_given_up_on_is_waited_for_before_the_next() {
    let (mut nvme, model) = started(Model::new(), 8);
    let data = pattern(1, SECTOR_SIZE);
    nvme.write(1, 5, &data, &mut patient()).unwrap();
    model.borrow_mut().hold_next = true;
    let mut back = vec![0; SECTOR_SIZE];
    assert_eq!(nvme.read(1, 9, &mut back, &mut patient()), Err(StorageError::Timeout));
    assert!(nvme.waiting_on_given_up());
    // The read of block 9, which is zeros, lands late in the buffer: had the write gone ahead, its data in
    // the buffer would have been overwritten before the controller took it, and zeros written.
    let other = pattern(2, SECTOR_SIZE);
    nvme.write(1, 5, &other, &mut patient()).unwrap();
    assert!(!nvme.waiting_on_given_up());
    assert_eq!(
        model.borrow().namespaces[0].bytes[5 * SECTOR_SIZE..6 * SECTOR_SIZE],
        other[..]
    );
    for _ in 0..10 {
        nvme.read(1, 5, &mut back, &mut patient()).unwrap();
        assert_eq!(back, other);
    }
}

#[test]
fn a_command_given_up_on_that_never_comes_stops_everything_until_a_reset() {
    let (mut nvme, model) = started(Model::new(), 8);
    model.borrow_mut().hold_next = true;
    model.borrow_mut().hold_polls = u32::MAX;
    let mut back = vec![0; SECTOR_SIZE];
    assert_eq!(nvme.read(1, 9, &mut back, &mut patient()), Err(StorageError::Timeout));
    // Nothing's sent while it might still land: the doorbell would let it.
    assert_eq!(nvme.write(1, 5, &back, &mut patient()), Err(StorageError::Timeout));
    assert_eq!(nvme.queue_pairs(&mut patient()), Err(StorageError::Timeout));
    model.borrow_mut().late.clear();
    nvme.start(true, 4, &mut patient()).unwrap();
    nvme.write(1, 5, &[4; SECTOR_SIZE], &mut patient()).unwrap();
}

#[test]
fn each_command_has_its_own_time() {
    let mut model = Model::new();
    model.mdts = 2;
    let (mut nvme, model) = started(model, 8);
    // Each command takes 30 looks of the 50 it's given, and a read of 40 KiB is three of them.
    model.borrow_mut().delay_polls = 30;
    let mut wait = patient();
    let mut back = vec![0; 80 * SECTOR_SIZE];
    nvme.read(1, 0, &mut back, &mut wait).unwrap();
    assert_eq!(wait.begun, 3);
}

#[test]
fn a_late_completion_for_another_command_is_passed_over() {
    let (mut nvme, model) = started(Model::new(), 8);
    // A completion whose identifier is nobody's, as a controller might post late.
    {
        let mut model = model.borrow_mut();
        let cq = model.cqs[1].unwrap();
        let at = cq.base + u64::from(cq.tail) * 16;
        model.put(at, 0);
        model.put(at + 8, 0);
        model.put(at + 12, 0xbeef | u32::from(cq.phase) << 16);
        let mut cq = cq;
        cq.tail += 1;
        model.cqs[1] = Some(cq);
    }
    let mut back = vec![0; SECTOR_SIZE];
    nvme.read(1, 0, &mut back, &mut patient()).unwrap();
    assert_eq!(nvme.stale(), 1);
}

#[test]
fn a_handler_can_tell_whether_a_completion_is_waiting() {
    let (mut nvme, model) = started(Model::new(), 8);
    let handle = Handle(model.clone());
    assert!(!completion_pending(&handle));
    model.borrow_mut().hold_next = true;
    let mut back = vec![0; SECTOR_SIZE];
    assert_eq!(nvme.read(1, 0, &mut back, &mut patient()), Err(StorageError::Timeout));
    assert!(!completion_pending(&handle));
    // The held completion's posted on the next doorbell, and isn't taken until it's waited for.
    {
        let mut model = model.borrow_mut();
        let late = model.late.remove(0);
        model.execute(late.0, &late.1);
    }
    assert!(completion_pending(&handle));
    nvme.read(1, 0, &mut back, &mut patient()).unwrap();
    assert!(!completion_pending(&handle));
}

#[test]
fn a_controller_that_never_gets_ready_times_out_and_a_fatal_one_fails() {
    let mut model = Model::new();
    model.never_ready = true;
    let handle = Handle(Rc::new(RefCell::new(model)));
    let mut nvme = Nvme::new(handle.clone(), handle, 8).unwrap();
    assert_eq!(nvme.start(false, 4, &mut patient()), Err(StorageError::Timeout));

    let mut model = Model::new();
    model.never_ready = true;
    model.fatal = true;
    let handle = Handle(Rc::new(RefCell::new(model)));
    let mut nvme = Nvme::new(handle.clone(), handle, 8).unwrap();
    assert_eq!(nvme.start(false, 4, &mut patient()), Err(StorageError::Device));
}

#[test]
fn errors_and_edges_are_reported() {
    let (mut nvme, model) = started(Model::new(), 8);
    let mut buffer = vec![0; 2 * SECTOR_SIZE];
    assert_eq!(
        nvme.read(1, 4095, &mut buffer, &mut patient()),
        Err(StorageError::OutOfRange)
    );
    assert_eq!(
        nvme.read(1, 0, &mut buffer[..100], &mut patient()),
        Err(StorageError::Misaligned)
    );
    assert_eq!(
        nvme.read(2, 0, &mut buffer, &mut patient()),
        Err(StorageError::NoDevice)
    );
    // 4096-byte blocks aren't what a BlockDevice is.
    assert_eq!(
        nvme.read(3, 0, &mut buffer, &mut patient()),
        Err(StorageError::Unsupported)
    );
    model.borrow_mut().fail_next = true;
    assert_eq!(nvme.write(1, 0, &buffer, &mut patient()), Err(StorageError::Device));
    nvme.write(1, 0, &buffer, &mut patient()).unwrap();
}

#[test]
fn the_namespaces_kept_are_no_more_than_asked_for() {
    let shared = Rc::new(RefCell::new(Model::new()));
    let handle = Handle(shared);
    let mut nvme = Nvme::new(handle.clone(), handle, 8).unwrap();
    nvme.start(false, 1, &mut patient()).unwrap();
    assert_eq!(nvme.namespaces().len(), 1);
}

#[test]
fn without_interrupts_the_queue_is_made_without_them() {
    let shared = Rc::new(RefCell::new(Model::new()));
    let handle = Handle(shared.clone());
    let mut nvme = Nvme::new(handle.clone(), handle, 8).unwrap();
    nvme.start(false, 4, &mut patient()).unwrap();
    nvme.write(1, 0, &[1; SECTOR_SIZE], &mut patient()).unwrap();
    assert!(!shared.borrow().cqs[1].unwrap().interrupts);
    assert_eq!(shared.borrow().interrupts, 0);
}

#[test]
fn a_second_start_begins_again() {
    let (mut nvme, _model) = started(Model::new(), 4);
    for _ in 0..3 {
        nvme.write(1, 0, &[2; SECTOR_SIZE], &mut patient()).unwrap();
    }
    nvme.start(true, 4, &mut patient()).unwrap();
    let mut back = [0; SECTOR_SIZE];
    nvme.read(1, 0, &mut back, &mut patient()).unwrap();
    assert_eq!(back, [2; SECTOR_SIZE]);
}

#[test]
fn memory_and_queue_sizes_are_checked() {
    let handle = Handle(Rc::new(RefCell::new(Model::new())));
    assert!(Nvme::new(handle.clone(), handle.clone(), 1).is_err());
    assert!(Nvme::new(handle.clone(), handle.clone(), MAX_IO_ENTRIES + 1).is_err());
    assert!(Nvme::new(handle.clone(), handle, MAX_IO_ENTRIES).is_ok());
}

#[test]
fn a_deadline_starts_again_with_each_command() {
    let mut deadline = Deadline::new(5000, 1000);
    assert!(!deadline.passed(5999));
    assert!(deadline.passed(6000));
    // A second command, started late in the first's time, has all of its own.
    deadline.begin(5500);
    assert!(!deadline.passed(10_499));
    assert!(deadline.passed(10_500));
    assert!(!Deadline::new(u64::MAX, 7).passed(u64::MAX - 1));
}
