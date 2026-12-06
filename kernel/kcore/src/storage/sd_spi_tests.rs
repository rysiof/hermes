//! SD's SPI mode against a card on the host, byte by byte as it would be on the wire, written from the
//! Physical Layer Specification: it checks every command's CRC7 and every written block's CRC16, answers
//! after a byte's delay, sends blocks between tokens with their CRC16, holds the line low while it
//! programs, and can be told to get a CRC wrong, send an error token, take its time, or never wake.

use super::*;
use crate::storage::sdmmc::CardKind;
use std::collections::VecDeque;
use std::vec;
use std::vec::Vec;

#[derive(PartialEq, Debug)]
enum Rx {
    /// Waiting for a command, or anything else.
    Idle,
    Command(Vec<u8>),
    /// After CMD24's R1: waiting for the start token.
    Token,
    Data(Vec<u8>),
}

struct Card {
    high_capacity: bool,
    version_1: bool,
    memory: Vec<u8>,
    selected: bool,
    clocks_before_first: usize,
    commands: usize,
    idle: bool,
    app: bool,
    crc_on: bool,
    polls_until_ready: usize,
    never_ready: bool,
    /// As QEMU 10.1's card: R1 never says idle, and only the OCR says when it's powered up, this many
    /// ACMD41s after R1 stops saying idle.
    quiet_idle: bool,
    ocr_busy_polls: usize,
    absent: bool,
    rx: Rx,
    out: VecDeque<u8>,
    write_address: usize,
    /// Faults to make: the CRC of the next N blocks read, an error token for the next read, a write's CRC
    /// refused, and how long a write keeps it busy.
    bad_read_crcs: usize,
    error_token_next: bool,
    refuse_next_write: bool,
    busy_bytes: usize,
    /// Whether the next write leaves it busy for ever, and whether reads are refused by R1.
    stick_after_write: bool,
    stuck: bool,
    refuse_reads: bool,
    blocks_read: usize,
    log: Vec<u8>,
    /// What each ACMD41 asked for.
    op_cond_arguments: Vec<u32>,
}

impl Card {
    fn new(high_capacity: bool, sectors: usize) -> Self {
        Self {
            high_capacity,
            version_1: false,
            memory: vec![0; sectors * SECTOR_SIZE],
            selected: false,
            clocks_before_first: 0,
            commands: 0,
            idle: true,
            app: false,
            crc_on: false,
            polls_until_ready: 3,
            never_ready: false,
            quiet_idle: false,
            ocr_busy_polls: 0,
            absent: false,
            rx: Rx::Idle,
            out: VecDeque::new(),
            write_address: 0,
            bad_read_crcs: 0,
            error_token_next: false,
            refuse_next_write: false,
            busy_bytes: 20,
            stick_after_write: false,
            stuck: false,
            refuse_reads: false,
            blocks_read: 0,
            log: Vec::new(),
            op_cond_arguments: Vec::new(),
        }
    }

    fn r1(&self, errors: u8) -> u8 {
        errors | if self.idle && !self.quiet_idle { R1_IDLE } else { 0 }
    }

    fn csd(&self) -> [u8; 16] {
        let sectors = self.memory.len() / SECTOR_SIZE;
        let mut bits = [0u32; 4];
        let mut set = |high: u32, low: u32, value: u32| {
            for bit in low..=high {
                if value >> (bit - low) & 1 != 0 {
                    bits[bit as usize / 32] |= 1 << (bit % 32);
                }
            }
        };
        if self.high_capacity {
            set(127, 126, 1);
            set(69, 48, (sectors / 1024 - 1) as u32);
        } else {
            set(83, 80, 9);
            set(73, 62, (sectors / 4 - 1) as u32);
            set(49, 47, 0);
        }
        let mut bytes = [0; 16];
        for (index, word) in bits.iter().rev().enumerate() {
            bytes[4 * index..4 * index + 4].copy_from_slice(&word.to_be_bytes());
        }
        bytes
    }

    fn respond(&mut self, bytes: &[u8]) {
        // Ncr: a byte before the answer.
        self.out.push_back(0xff);
        self.out.extend(bytes);
    }

    /// A block after its token, with any fault asked for if it's a read of the memory.
    fn block(&mut self, data: &[u8], faults: bool) {
        self.out.push_back(0xff);
        if faults && core::mem::take(&mut self.error_token_next) {
            // An out of range error token.
            self.out.push_back(0x08);
            return;
        }
        self.out.push_back(TOKEN_START);
        self.out.extend(data);
        let mut crc = crc16(data);
        if faults && self.bad_read_crcs > 0 {
            self.bad_read_crcs -= 1;
            crc ^= 0x0100;
        }
        self.out.extend(crc.to_be_bytes());
    }

    fn offset(&self, argument: u32) -> Option<usize> {
        let at = if self.high_capacity {
            argument as usize * SECTOR_SIZE
        } else {
            assert_eq!(argument as usize % SECTOR_SIZE, 0, "byte addressing by whole blocks");
            argument as usize
        };
        (at + SECTOR_SIZE <= self.memory.len()).then_some(at)
    }

    fn execute(&mut self, frame: &[u8]) {
        self.commands += 1;
        self.log.push(frame[0] & 0x3f);
        if self.commands == 1 {
            assert!(self.clocks_before_first >= 10, "74 clocks deselected first");
        }
        let index = frame[0] & 0x3f;
        let argument = u32::from_be_bytes([frame[1], frame[2], frame[3], frame[4]]);
        // CMD0 and CMD8 are always checked, the rest once CMD59 turns it on.
        if (self.crc_on || index == 0 || index == 8) && crc7(&frame[..5]) != frame[5] {
            let r1 = self.r1(R1_CRC_ERROR);
            self.respond(&[r1]);
            return;
        }
        let app = core::mem::take(&mut self.app);
        match (app, index) {
            (_, 0) => {
                self.idle = true;
                let r1 = self.r1(0);
                self.respond(&[r1]);
            }
            (_, 8) if self.version_1 => {
                let r1 = self.r1(R1_ILLEGAL_COMMAND);
                self.respond(&[r1]);
            }
            (_, 8) => {
                let r1 = self.r1(0);
                let echo = (argument & 0xfff).to_be_bytes();
                self.respond(&[r1, echo[0], echo[1], echo[2], echo[3]]);
            }
            (_, 59) => {
                self.crc_on = argument & 1 != 0;
                let r1 = self.r1(0);
                self.respond(&[r1]);
            }
            (_, 55) => {
                self.app = true;
                let r1 = self.r1(0);
                self.respond(&[r1]);
            }
            (true, 41) => {
                self.op_cond_arguments.push(argument);
                if !self.never_ready {
                    if self.polls_until_ready == 0 {
                        self.idle = false;
                    } else {
                        self.polls_until_ready -= 1;
                    }
                }
                let r1 = self.r1(0);
                self.respond(&[r1]);
            }
            (_, 58) => {
                let r1 = self.r1(0);
                let powered = !self.idle && self.ocr_busy_polls == 0;
                if !self.idle && self.ocr_busy_polls > 0 {
                    self.ocr_busy_polls -= 1;
                }
                let ocr: u32 =
                    0x00ff_8000 | if powered { 1 << 31 } else { 0 } | if self.high_capacity { 1 << 30 } else { 0 };
                let b = ocr.to_be_bytes();
                self.respond(&[r1, b[0], b[1], b[2], b[3]]);
            }
            (_, 9) => {
                self.respond(&[0]);
                let csd = self.csd();
                self.block(&csd, false);
            }
            (_, 16) => {
                assert!(!self.high_capacity);
                assert_eq!(argument, 512);
                self.respond(&[0]);
            }
            (_, 13) => self.respond(&[0, 0]),
            (_, 17) if self.refuse_reads => self.respond(&[1 << 6]),
            (_, 17) => match self.offset(argument) {
                Some(at) => {
                    self.respond(&[0]);
                    self.blocks_read += 1;
                    let data = self.memory[at..at + SECTOR_SIZE].to_vec();
                    self.block(&data, true);
                }
                None => self.respond(&[1 << 5]),
            },
            (_, 24) => match self.offset(argument) {
                Some(at) => {
                    self.respond(&[0]);
                    self.write_address = at;
                    self.rx = Rx::Token;
                }
                None => self.respond(&[1 << 5]),
            },
            _ => {
                let r1 = self.r1(R1_ILLEGAL_COMMAND);
                self.respond(&[r1]);
            }
        }
    }

    fn take(&mut self, byte: u8) -> u8 {
        if !self.selected {
            if self.commands == 0 {
                self.clocks_before_first += 1;
            }
            return 0xff;
        }
        let answer = self.out.pop_front().unwrap_or(if self.stuck { 0 } else { 0xff });
        match core::mem::replace(&mut self.rx, Rx::Idle) {
            Rx::Idle if byte & 0xc0 == 0x40 => self.rx = Rx::Command(vec![byte]),
            Rx::Idle => {}
            Rx::Command(mut frame) => {
                frame.push(byte);
                if frame.len() == 6 {
                    assert!(self.out.is_empty(), "a command while the card was still answering");
                    self.execute(&frame);
                } else {
                    self.rx = Rx::Command(frame);
                }
            }
            Rx::Token if byte == TOKEN_START => {
                assert!(
                    self.out.is_empty(),
                    "the token came before R1 was read and a byte gone by"
                );
                self.rx = Rx::Data(Vec::new());
            }
            Rx::Token => {
                assert_eq!(byte, 0xff, "only idle bytes before the token");
                self.rx = Rx::Token;
            }
            Rx::Data(mut data) => {
                data.push(byte);
                if data.len() < SECTOR_SIZE + 2 {
                    self.rx = Rx::Data(data);
                } else {
                    let crc = u16::from_be_bytes([data[SECTOR_SIZE], data[SECTOR_SIZE + 1]]);
                    let good = crc == crc16(&data[..SECTOR_SIZE]) && !core::mem::take(&mut self.refuse_next_write);
                    if good {
                        let at = self.write_address;
                        self.memory[at..at + SECTOR_SIZE].copy_from_slice(&data[..SECTOR_SIZE]);
                        self.out.push_back(DATA_ACCEPTED << 1 | 1);
                        self.out.extend(core::iter::repeat_n(0, self.busy_bytes));
                        self.stuck = core::mem::take(&mut self.stick_after_write);
                    } else {
                        self.out.push_back(DATA_CRC_ERROR << 1 | 1);
                    }
                }
            }
        }
        answer
    }
}

impl SdSpiBus for &mut Card {
    fn select(&mut self, selected: bool) -> Result<(), StorageError> {
        self.selected = selected;
        Ok(())
    }

    fn exchange(&mut self, data: &mut [u8]) -> Result<(), StorageError> {
        for byte in data {
            *byte = if self.absent { 0xff } else { self.take(*byte) };
        }
        Ok(())
    }

    fn set_clock(&mut self, hz: u32) -> Result<(), StorageError> {
        assert!(hz <= 25_000_000);
        Ok(())
    }
}

fn pattern(seed: usize) -> Vec<u8> {
    (0..2 * SECTOR_SIZE).map(|i| ((i * 7 + seed) % 251) as u8).collect()
}

#[test]
fn the_crcs_are_the_standards() {
    // CMD0's and CMD8's, which every card checks, as the standard gives them.
    assert_eq!(frame(0, 0), [0x40, 0, 0, 0, 0, 0x95]);
    assert_eq!(frame(8, 0x1aa), [0x48, 0, 0, 1, 0xaa, 0x87]);
    // 512 bytes of 0xff, as the standard's example has it.
    assert_eq!(crc16(&[0xff; 512]), 0x7fa1);
    assert_eq!(crc16(b"123456789"), 0x31c3);
}

#[test]
fn a_high_capacity_card_is_identified_and_addressed_by_sector() {
    let mut fake = Card::new(true, 4096);
    let mut card = SpiCard::new(&mut fake).unwrap();
    assert_eq!(card.kind(), CardKind::SdHigh);
    assert_eq!(card.sector_count(), 4096);
    let data = pattern(1);
    card.write(9, &data).unwrap();
    let mut back = vec![0; data.len()];
    card.read(9, &mut back).unwrap();
    assert_eq!(back, data);
    drop(card);
    assert_eq!(fake.memory[9 * SECTOR_SIZE..11 * SECTOR_SIZE], data[..]);
    assert!(fake.crc_on, "CRCs asked for");
}

#[test]
fn a_standard_card_is_addressed_by_byte() {
    let mut fake = Card::new(false, 2048);
    let mut card = SpiCard::new(&mut fake).unwrap();
    assert_eq!(card.kind(), CardKind::SdStandard);
    assert_eq!(card.sector_count(), 2048);
    let data = pattern(2);
    card.write(2046, &data).unwrap();
    let mut back = vec![0; data.len()];
    card.read(2046, &mut back).unwrap();
    assert_eq!(back, data);
    assert_eq!(card.read(2047, &mut back), Err(StorageError::OutOfRange));
}

#[test]
fn a_version_1_card_never_asks_for_high_capacity() {
    let mut fake = Card::new(false, 1024);
    fake.version_1 = true;
    let card = SpiCard::new(&mut fake).unwrap();
    assert_eq!(card.kind(), CardKind::SdStandard);
    drop(card);
    assert!(!fake.op_cond_arguments.is_empty());
    assert!(fake.op_cond_arguments.iter().all(|argument| argument & 1 << 30 == 0));
}

#[test]
fn a_card_whose_r1_never_says_idle_is_ready_by_its_ocr() {
    let mut fake = Card::new(true, 2048);
    fake.quiet_idle = true;
    fake.ocr_busy_polls = 4;
    let mut card = SpiCard::new(&mut fake).unwrap();
    assert_eq!(card.kind(), CardKind::SdHigh);
    let mut back = [0; SECTOR_SIZE];
    card.read(0, &mut back).unwrap();
    drop(card);
    assert_eq!(fake.ocr_busy_polls, 0);
    // A card that says nothing at all, R1 or OCR, is never taken as ready.
    let mut fake = Card::new(true, 2048);
    fake.quiet_idle = true;
    fake.never_ready = true;
    assert_eq!(SpiCard::new(&mut fake).err(), Some(StorageError::Timeout));
}

#[test]
fn a_block_read_with_a_bad_crc_is_read_again() {
    let mut fake = Card::new(true, 1024);
    let mut card = SpiCard::new(&mut fake).unwrap();
    card.write(3, &pattern(3)[..SECTOR_SIZE]).unwrap();
    drop(card);
    fake.bad_read_crcs = 2;
    let mut card = SpiCard::new(&mut fake).unwrap();
    let mut back = [0; SECTOR_SIZE];
    card.read(3, &mut back).unwrap();
    assert_eq!(back[..], pattern(3)[..SECTOR_SIZE]);
    assert_eq!(card.retries(), 2);
    drop(card);
    // One that never comes right is an error, not wrong data.
    fake.bad_read_crcs = 100;
    let mut card = SpiCard::new(&mut fake).unwrap();
    assert_eq!(card.read(3, &mut back), Err(StorageError::Device));
}

#[test]
fn an_error_token_fails_the_read() {
    let mut fake = Card::new(true, 1024);
    let mut card = SpiCard::new(&mut fake).unwrap();
    drop(card);
    fake.error_token_next = true;
    card = SpiCard::new(&mut fake).unwrap();
    let mut back = [0; SECTOR_SIZE];
    assert_eq!(card.read(0, &mut back), Err(StorageError::Device));
    // And the card goes on.
    card.read(0, &mut back).unwrap();
}

#[test]
fn a_refused_write_fails_and_a_busy_card_is_waited_for() {
    let mut fake = Card::new(true, 1024);
    fake.busy_bytes = 5000;
    let mut card = SpiCard::new(&mut fake).unwrap();
    card.write(1, &[7; SECTOR_SIZE]).unwrap();
    drop(card);
    fake.refuse_next_write = true;
    let mut card = SpiCard::new(&mut fake).unwrap();
    assert_eq!(card.write(2, &[8; SECTOR_SIZE]), Err(StorageError::Device));
    card.write(2, &[8; SECTOR_SIZE]).unwrap();
    let mut back = [0; SECTOR_SIZE];
    card.read(1, &mut back).unwrap();
    assert_eq!(back, [7; SECTOR_SIZE]);
}

#[test]
fn no_card_and_a_card_that_never_wakes_are_reported() {
    let mut fake = Card::new(true, 1024);
    fake.absent = true;
    assert_eq!(SpiCard::new(&mut fake).err(), Some(StorageError::NoDevice));
    let mut fake = Card::new(true, 1024);
    fake.never_ready = true;
    assert_eq!(SpiCard::new(&mut fake).err(), Some(StorageError::Timeout));
}

#[test]
fn a_command_with_a_wrong_crc_is_refused_by_the_card() {
    // The model checks every CRC7 once CRCs are on, so getting through identification and transfers at all
    // shows they're right; this shows the model does refuse a wrong one.
    let mut fake = Card::new(true, 1024);
    fake.selected = true;
    fake.clocks_before_first = 10;
    let mut bad = frame(0, 0);
    bad[5] ^= 0x02;
    for byte in bad {
        fake.take(byte);
    }
    let answer: Vec<u8> = (0..2).map(|_| fake.take(0xff)).collect();
    assert_eq!(answer[1] & R1_CRC_ERROR, R1_CRC_ERROR);
}

#[test]
fn a_card_busy_for_ever_times_out() {
    let mut fake = Card::new(true, 1024);
    fake.stick_after_write = true;
    let mut card = SpiCard::new(&mut fake).unwrap();
    assert_eq!(card.write(0, &[1; SECTOR_SIZE]), Err(StorageError::Timeout));
}

#[test]
fn a_command_the_card_refuses_fails() {
    let mut fake = Card::new(true, 1024);
    fake.refuse_reads = true;
    let mut card = SpiCard::new(&mut fake).unwrap();
    let mut back = [0; SECTOR_SIZE];
    assert_eq!(card.read(0, &mut back), Err(StorageError::Device));
}
