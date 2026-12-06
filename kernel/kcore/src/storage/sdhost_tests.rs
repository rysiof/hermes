//! The SDHost against a model of it written from the BCM2835's registers as Linux and QEMU use them, with a
//! card behind it that answers what sdmmc sends: its FIFO fills and drains a word at a time as SDEDM is
//! looked at, a busy wait ends a few looks later, and it can be told to time a command out, get a block's
//! CRC wrong, or never take a written block.

use super::*;
use crate::storage::BlockDevice;
use crate::storage::sdmmc::{Card, CardKind};
use std::collections::VecDeque;
use std::vec;
use std::vec::Vec;

const SECTORS: usize = 2048;

struct Model {
    cmd: u32,
    arg: u32,
    status: u32,
    config: u32,
    rsp: [u32; 4],
    hbct: u32,
    hblc: u32,
    cdiv: u32,
    vdd: u32,
    fifo: VecDeque<u32>,
    /// The block under way: bytes left, and whether it's a read.
    left: usize,
    reading: bool,
    at: usize,
    busy_looks: u32,
    memory: Vec<u8>,
    app: bool,
    /// Faults: a command index that times out, a CRC16 error on reads, a write that never drains.
    time_out: Option<u8>,
    crc16_errors: bool,
    stuck_write: bool,
    commands: Vec<(u8, u32)>,
}

impl Model {
    fn new() -> Self {
        Self {
            cmd: 0,
            arg: 0,
            status: 0,
            config: 0,
            rsp: [0; 4],
            hbct: 0,
            hblc: 0,
            cdiv: 0,
            vdd: 0,
            fifo: VecDeque::new(),
            left: 0,
            reading: false,
            at: 0,
            busy_looks: 0,
            memory: vec![0; SECTORS * SECTOR_SIZE],
            app: false,
            time_out: None,
            crc16_errors: false,
            stuck_write: false,
            commands: Vec::new(),
        }
    }

    fn csd(&self) -> [u32; 4] {
        // Version 2: C_SIZE in bits 69 to 48, in units of 512 KiB, and a CRC byte at the bottom.
        let size = (SECTORS / 1024 - 1) as u32;
        [0xab, size << 16, size >> 16, 1 << 30]
    }

    fn execute(&mut self) {
        let index = (self.cmd & 0x3f) as u8;
        self.commands.push((index, self.arg));
        assert_eq!(self.vdd, 1, "the card's powered");
        assert_eq!(self.busy_looks, 0, "a command while the card's still busy");
        if Some(index) == self.time_out {
            self.cmd |= SDCMD_FAIL;
            self.status |= SDHSTS_CMD_TIME_OUT;
            return;
        }
        let app = core::mem::take(&mut self.app);
        let response = match (app, index) {
            (_, 0) => None,
            (_, 8) => Some([self.arg, 0, 0, 0]),
            (_, 55) => {
                self.app = true;
                Some([0x120, 0, 0, 0])
            }
            (true, 41) => Some([1 << 31 | 1 << 30, 0, 0, 0]),
            (_, 2) => Some([0x1100, 0x2233, 0x4455, 0x6677]),
            (_, 3) => Some([0x4567 << 16, 0, 0, 0]),
            (_, 9) => Some(self.csd()),
            (_, 7) => {
                assert!(self.cmd & SDCMD_BUSYWAIT != 0, "select is R1b");
                self.busy_looks = 3;
                Some([0, 0, 0, 0])
            }
            (_, 13) => Some([0x900, 0, 0, 0]),
            (_, 17) | (_, 24) => {
                let read = index == 17;
                assert_eq!(
                    self.cmd & (SDCMD_READ | SDCMD_WRITE),
                    if read { SDCMD_READ } else { SDCMD_WRITE }
                );
                assert_eq!((self.hbct, self.hblc), (512, 1), "the block's size and count first");
                self.left = 512;
                self.reading = read;
                self.at = self.arg as usize * SECTOR_SIZE;
                Some([0x900, 0, 0, 0])
            }
            _ => panic!("unexpected command {index}"),
        };
        match response {
            None => assert!(self.cmd & SDCMD_NO_RESPONSE != 0, "CMD{index} has no response"),
            Some(words) => {
                assert_eq!(self.cmd & SDCMD_NO_RESPONSE, 0);
                let long = index == 2 || index == 9;
                assert_eq!(self.cmd & SDCMD_LONG_RESPONSE != 0, long, "CMD{index}'s length");
                self.rsp = words;
            }
        }
    }

    /// The FIFO moves a word each time it's looked at.
    fn step(&mut self) {
        if self.left == 0 {
            return;
        }
        if self.reading && self.fifo.len() < FIFO_WORDS as usize {
            let word = u32::from_le_bytes(self.memory[self.at..self.at + 4].try_into().unwrap());
            self.fifo.push_back(word);
            self.at += 4;
            self.left -= 4;
            if self.left == 0 && self.crc16_errors {
                self.status |= SDHSTS_CRC16_ERROR;
            }
        } else if !self.reading && !self.stuck_write {
            if let Some(word) = self.fifo.pop_front() {
                self.memory[self.at..self.at + 4].copy_from_slice(&word.to_le_bytes());
                self.at += 4;
                self.left -= 4;
            }
        }
    }

    fn edm(&self) -> u32 {
        let fsm = if self.left == 0 { SDEDM_FSM_DATAMODE } else { 2 };
        (self.fifo.len() as u32) << 4 | fsm
    }
}

impl Regs for Model {
    fn read(&mut self, offset: usize) -> u32 {
        match offset {
            SDCMD => self.cmd,
            SDHSTS => {
                if self.busy_looks > 0 {
                    self.busy_looks -= 1;
                    if self.busy_looks == 0 && self.config & 1 << 10 != 0 {
                        self.status |= SDHSTS_BUSY;
                    }
                }
                self.status
            }
            SDEDM => {
                let edm = self.edm();
                self.step();
                edm
            }
            SDDATA => {
                let word = self.fifo.pop_front().expect("the FIFO read empty");
                self.step();
                word
            }
            _ if (SDRSP0..SDRSP0 + 16).contains(&offset) => self.rsp[(offset - SDRSP0) / 4],
            _ => panic!("read of {offset:#x}"),
        }
    }

    fn write(&mut self, offset: usize, value: u32) {
        match offset {
            SDCMD => {
                self.cmd = value;
                if value & SDCMD_NEW != 0 {
                    self.execute();
                    self.cmd &= !SDCMD_NEW;
                }
            }
            SDARG => self.arg = value,
            SDHSTS => self.status &= !value,
            SDHCFG => self.config = value,
            SDVDD => self.vdd = value,
            SDCDIV => self.cdiv = value,
            SDHBCT => self.hbct = value,
            SDHBLC => self.hblc = value,
            SDTOUT => {}
            SDDATA => {
                assert!(
                    self.fifo.len() < FIFO_WORDS as usize,
                    "a word written to a full FIFO is lost"
                );
                self.fifo.push_back(value);
            }
            _ => panic!("write of {offset:#x}"),
        }
    }
}

fn open_card(model: &mut Model) -> Card<Sdhost<&mut Model>> {
    Card::new(Sdhost::new(model, 250_000_000)).unwrap()
}

impl Regs for &mut Model {
    fn read(&mut self, offset: usize) -> u32 {
        (**self).read(offset)
    }

    fn write(&mut self, offset: usize, value: u32) {
        (**self).write(offset, value)
    }
}

#[test]
fn a_card_is_identified_through_it_with_long_responses_whole() {
    let mut model = Model::new();
    let card = open_card(&mut model);
    assert_eq!(card.kind(), CardKind::SdHigh);
    assert_eq!(card.sector_count(), SECTORS as u64);
    drop(card);
    // CMD0 with no response, and the select as a busy wait.
    assert!(model.commands.iter().any(|(index, _)| *index == 0));
    assert_eq!(model.status & SDHSTS_BUSY, 0, "the busy wait's flag cleared");
}

#[test]
fn blocks_go_through_the_fifo_both_ways() {
    let mut model = Model::new();
    let mut card = open_card(&mut model);
    let data: Vec<u8> = (0..3 * SECTOR_SIZE).map(|i| (i % 253) as u8).collect();
    card.write(100, &data).unwrap();
    let mut back = vec![0; data.len()];
    card.read(100, &mut back).unwrap();
    assert_eq!(back, data);
    drop(card);
    assert_eq!(model.memory[100 * SECTOR_SIZE..103 * SECTOR_SIZE], data[..]);
}

#[test]
fn a_command_that_times_out_is_reported() {
    let mut model = Model::new();
    model.time_out = Some(8);
    // No CMD8 is an old card, and on to ACMD41.
    let mut host = Sdhost::new(&mut model, 250_000_000);
    host.init().unwrap();
    assert_eq!(host.command(8, 0x1aa, Response::Short), Err(StorageError::Timeout));
    assert_eq!(host.command(13, 0, Response::Short), Ok([0x900, 0, 0, 0]));
}

#[test]
fn a_block_with_a_bad_crc_is_an_error() {
    let mut model = Model::new();
    let mut card = open_card(&mut model);
    card.write(0, &[1; SECTOR_SIZE]).unwrap();
    drop(card);
    model.crc16_errors = true;
    let mut card = open_card(&mut model);
    let mut back = [0; SECTOR_SIZE];
    assert_eq!(card.read(0, &mut back), Err(StorageError::Device));
}

#[test]
fn a_write_that_never_drains_times_out() {
    let mut model = Model::new();
    let mut card = open_card(&mut model);
    card.write(0, &[1; SECTOR_SIZE]).unwrap();
    drop(card);
    model.stuck_write = true;
    let mut card = open_card(&mut model);
    assert_eq!(card.write(0, &[2; SECTOR_SIZE]), Err(StorageError::Timeout));
}

#[test]
fn the_card_clock_is_at_or_below_what_was_asked_for() {
    assert_eq!(Sdhost::<Model>::divider(250_000_000, 400_000), 623);
    assert_eq!(Sdhost::<Model>::divider(250_000_000, 25_000_000), 8);
    assert_eq!(Sdhost::<Model>::divider(250_000_000, 250_000_000), 0);
    assert_eq!(Sdhost::<Model>::divider(250_000_000, 1_000), 0x7ff);
    for hz in [400_000, 20_000_000, 25_000_000, 50_000_000] {
        assert!(250_000_000 / (Sdhost::<Model>::divider(250_000_000, hz) + 2) <= hz);
    }
}
