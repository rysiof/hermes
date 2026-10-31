//! A SPI NOR chip with no hardware behind it, for `hermes,sim-spi`, from JEDEC's JESD216 and the
//! common commands in chips' datasheets, a byte at a time as it comes down the wire.
//!
//! The same hand wrote this and `storage::spi_nor`, so passing against it shows they agree, which is
//! less than a real chip agreeing. It keeps to the rules that make flash awkward, though, which a
//! program in RAM wouldn't: write enable, bits only cleared, a page wrapping, and being busy after.

const CMD_WRITE_ENABLE: u8 = 0x06;
const CMD_WRITE_DISABLE: u8 = 0x04;
const CMD_READ_STATUS: u8 = 0x05;
const CMD_READ: u8 = 0x03;
const CMD_READ_4B: u8 = 0x13;
const CMD_PAGE_PROGRAM: u8 = 0x02;
const CMD_PAGE_PROGRAM_4B: u8 = 0x12;
const CMD_SECTOR_ERASE: u8 = 0x20;
const CMD_SECTOR_ERASE_4B: u8 = 0x21;
const CMD_READ_ID: u8 = 0x9f;
const CMD_READ_SFDP: u8 = 0x5a;

const STATUS_BUSY: u8 = 1 << 0;
const STATUS_WEL: u8 = 1 << 1;

const PAGE_SIZE: usize = 256;
const SECTOR_SIZE: usize = 4096;
const BASIC_TABLE_AT: u32 = 0x30;

/// Who it says it is, and what it says about itself.
#[derive(Clone, Copy, Debug)]
pub struct SimNorParams {
    pub jedec_id: [u8; 3],
    pub sfdp: bool,
    /// How many status reads it stays busy for after being given work.
    pub busy_polls: u32,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Phase {
    Idle,
    /// Collecting an address, with how many bytes are still to come.
    Address {
        command: u8,
        left: u8,
    },
    /// Skipping SFDP's one dummy byte.
    Dummy,
    SendId {
        at: usize,
    },
    SendStatus,
    SendMemory,
    SendSfdp,
    Programming,
    /// A command it ignores, which the rest of the transaction is ignored with.
    Ignored,
    /// An erase with its address, waiting for chip select to go away, as real ones do.
    EraseReady,
}

pub struct SimNor<M> {
    memory: M,
    params: SimNorParams,
    phase: Phase,
    address: u32,
    write_enabled: bool,
    enable_pending: bool,
    disable_pending: bool,
    busy: u32,
    page: [u8; PAGE_SIZE],
    programmed: [bool; PAGE_SIZE],
    page_at: usize,
    programmed_count: usize,
    wraps: u32,
    rejected: u32,
    selected: bool,
}

impl<M: AsRef<[u8]> + AsMut<[u8]>> SimNor<M> {
    pub const fn new(memory: M, params: SimNorParams) -> Self {
        Self {
            memory,
            params,
            phase: Phase::Idle,
            address: 0,
            write_enabled: false,
            enable_pending: false,
            disable_pending: false,
            busy: 0,
            page: [0; PAGE_SIZE],
            programmed: [false; PAGE_SIZE],
            page_at: 0,
            programmed_count: 0,
            wraps: 0,
            rejected: 0,
            selected: false,
        }
    }

    pub fn memory(&self) -> &[u8] {
        self.memory.as_ref()
    }

    /// Makes it as if it's just been erased.
    pub fn erase_all(&mut self) {
        self.memory.as_mut().fill(0xff);
    }

    /// How many times a program ran off the end of its page.
    pub fn wraps(&self) -> u32 {
        self.wraps
    }

    /// How many programs and erases it ignored, for want of a write enable or for being busy.
    pub fn rejected(&self) -> u32 {
        self.rejected
    }

    pub fn select(&mut self) {
        self.selected = true;
        self.phase = Phase::Idle;
        self.programmed_count = 0;
        self.programmed = [false; PAGE_SIZE];
        self.page_at = 0;
    }

    fn start_command(&mut self, command: u8) {
        self.phase = match command {
            CMD_READ_STATUS => Phase::SendStatus,
            // Nothing else gets through while it's busy.
            _ if self.busy > 0 => {
                self.rejected += 1;
                Phase::Ignored
            }
            CMD_WRITE_ENABLE => {
                self.enable_pending = true;
                Phase::Idle
            }
            CMD_WRITE_DISABLE => {
                self.disable_pending = true;
                Phase::Idle
            }
            CMD_READ_ID => Phase::SendId { at: 0 },
            CMD_READ | CMD_PAGE_PROGRAM | CMD_SECTOR_ERASE | CMD_READ_SFDP => Phase::Address { command, left: 3 },
            CMD_READ_4B | CMD_PAGE_PROGRAM_4B | CMD_SECTOR_ERASE_4B => Phase::Address { command, left: 4 },
            _ => Phase::Ignored,
        };
        self.address = 0;
    }

    fn after_address(&mut self, command: u8) -> Phase {
        match command {
            CMD_READ | CMD_READ_4B => Phase::SendMemory,
            CMD_READ_SFDP => Phase::Dummy,
            CMD_PAGE_PROGRAM | CMD_PAGE_PROGRAM_4B => {
                self.page_at = self.address as usize;
                Phase::Programming
            }
            _ => Phase::EraseReady,
        }
    }

    fn memory_byte(&mut self) -> u8 {
        let memory = self.memory.as_ref();
        let byte = memory[self.address as usize % memory.len()];
        self.address = ((self.address as usize + 1) % memory.len()) as u32;
        byte
    }

    fn sfdp_byte(&mut self) -> u8 {
        let at = self.address;
        self.address += 1;
        if !self.params.sfdp {
            return 0xff;
        }
        let bits = (self.memory.as_ref().len() * 8 - 1) as u32;
        let header = [
            b'S',
            b'F',
            b'D',
            b'P',
            0,
            1,
            0,
            0xff,
            0,
            0,
            1,
            9,
            BASIC_TABLE_AT as u8,
            0,
            0,
            0xff,
        ];
        if let Some(byte) = header.get(at as usize) {
            return *byte;
        }
        let density_at = BASIC_TABLE_AT + 4;
        if (density_at..density_at + 4).contains(&at) {
            return bits.to_le_bytes()[(at - density_at) as usize];
        }
        0xff
    }

    /// One byte each way.
    pub fn exchange(&mut self, byte: u8) -> u8 {
        match self.phase {
            Phase::Idle => {
                self.start_command(byte);
                0xff
            }
            Phase::Address { command, left } => {
                self.address = self.address << 8 | u32::from(byte);
                self.phase = if left == 1 {
                    self.after_address(command)
                } else {
                    Phase::Address {
                        command,
                        left: left - 1,
                    }
                };
                0xff
            }
            Phase::Dummy => {
                self.phase = Phase::SendSfdp;
                0xff
            }
            Phase::SendId { at } => {
                self.phase = Phase::SendId { at: at + 1 };
                self.params.jedec_id.get(at).copied().unwrap_or(0)
            }
            Phase::SendStatus => {
                let status = (u8::from(self.busy > 0) * STATUS_BUSY) | (u8::from(self.write_enabled) * STATUS_WEL);
                self.busy = self.busy.saturating_sub(1);
                status
            }
            Phase::SendMemory => self.memory_byte(),
            Phase::SendSfdp => self.sfdp_byte(),
            Phase::Programming => {
                let offset = (self.page_at + self.programmed_count) % PAGE_SIZE;
                if self.programmed_count == PAGE_SIZE - self.page_at % PAGE_SIZE {
                    self.wraps += 1;
                }
                self.page[offset] = byte;
                self.programmed[offset] = true;
                self.programmed_count += 1;
                0xff
            }
            Phase::Ignored | Phase::EraseReady => 0xff,
        }
    }

    /// Chip select going away is what sets off whatever was asked for.
    pub fn deselect(&mut self) {
        self.selected = false;
        match self.phase {
            Phase::Programming => {
                if self.write_enabled {
                    let start = self.page_at / PAGE_SIZE * PAGE_SIZE;
                    let size = self.memory.as_ref().len();
                    for at in 0..PAGE_SIZE {
                        if self.programmed[at] {
                            // It can only clear bits.
                            self.memory.as_mut()[(start + at) % size] &= self.page[at];
                        }
                    }
                    self.busy = self.params.busy_polls;
                    self.write_enabled = false;
                } else {
                    self.rejected += 1;
                }
            }
            Phase::EraseReady => {
                if self.write_enabled {
                    let size = self.memory.as_ref().len();
                    let start = self.address as usize / SECTOR_SIZE * SECTOR_SIZE;
                    if start + SECTOR_SIZE <= size {
                        self.memory.as_mut()[start..start + SECTOR_SIZE].fill(0xff);
                    }
                    self.busy = self.params.busy_polls;
                    self.write_enabled = false;
                } else {
                    self.rejected += 1;
                }
            }
            _ => {}
        }
        if self.enable_pending {
            self.write_enabled = true;
        }
        if self.disable_pending {
            self.write_enabled = false;
        }
        self.enable_pending = false;
        self.disable_pending = false;
        self.phase = Phase::Idle;
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::storage::spi_nor::{SpiBus, SpiNor};
    use super::super::super::storage::{Flash, StorageError};
    use super::*;
    use crate::testutil::Rng;
    use std::vec;
    use std::vec::Vec;

    struct Wire<'a, M>(&'a mut SimNor<M>);

    impl<M: AsRef<[u8]> + AsMut<[u8]>> SpiBus for Wire<'_, M> {
        fn transfer(&mut self, command: &[u8], out: &[u8], input: &mut [u8]) -> Result<(), StorageError> {
            self.0.select();
            for byte in command.iter().chain(out) {
                self.0.exchange(*byte);
            }
            for byte in input {
                *byte = self.0.exchange(0);
            }
            self.0.deselect();
            Ok(())
        }
    }

    fn params(sfdp: bool, busy_polls: u32) -> SimNorParams {
        SimNorParams {
            jedec_id: [0xef, 0x40, 0x16],
            sfdp,
            busy_polls,
        }
    }

    #[test]
    fn it_can_only_clear_bits() {
        let mut chip = SimNor::new(vec![0xffu8; 8192], params(false, 0));
        let mut nor = SpiNor::new(Wire(&mut chip), 8192).unwrap();
        nor.write(0, &[0xf0]).unwrap();
        nor.write(0, &[0x3c]).unwrap();
        let mut back = [0];
        nor.read(0, &mut back).unwrap();
        assert_eq!(back, [0x30]);
    }

    #[test]
    fn a_program_past_its_page_comes_back_around() {
        let mut chip = SimNor::new(vec![0xffu8; 8192], params(false, 0));
        let mut wire = Wire(&mut chip);
        wire.transfer(&[CMD_WRITE_ENABLE], &[], &mut []).unwrap();
        wire.transfer(&[CMD_PAGE_PROGRAM, 0, 0, 254], &[1, 2, 3], &mut [])
            .unwrap();
        assert_eq!(chip.wraps(), 1);
        assert_eq!(chip.memory()[254..256], [1, 2]);
        assert_eq!(chip.memory()[0], 3);
        assert_eq!(chip.memory()[256], 0xff);
    }

    #[test]
    fn without_write_enable_or_while_busy_nothing_happens() {
        let mut chip = SimNor::new(vec![0xffu8; 8192], params(false, 2));
        let mut wire = Wire(&mut chip);
        wire.transfer(&[CMD_PAGE_PROGRAM, 0, 0, 0], &[0], &mut []).unwrap();
        assert_eq!(wire.0.rejected(), 1);
        assert_eq!(wire.0.memory()[0], 0xff);
        wire.transfer(&[CMD_SECTOR_ERASE, 0, 0, 0], &[], &mut []).unwrap();
        assert_eq!(wire.0.rejected(), 2);

        wire.transfer(&[CMD_WRITE_ENABLE], &[], &mut []).unwrap();
        wire.transfer(&[CMD_PAGE_PROGRAM, 0, 0, 0], &[0], &mut []).unwrap();
        assert_eq!(wire.0.memory()[0], 0);
        wire.transfer(&[CMD_WRITE_ENABLE], &[], &mut []).unwrap();
        assert_eq!(wire.0.rejected(), 3, "busy, so that wasn't taken");
        let mut status = [0xff];
        wire.transfer(&[CMD_READ_STATUS], &[], &mut status).unwrap();
        assert_eq!(status[0] & STATUS_BUSY, STATUS_BUSY);
    }

    /// `SpiNor` at random over the chip, compared with what flash's rules say memory should hold.
    #[test]
    fn random_requests_match_flash_rules() {
        const SIZE: usize = 64 * 1024;
        for (seed, sfdp, busy) in [(1, true, 0), (2, false, 3), (3, true, 11)] {
            let mut rng = Rng::new(seed * 0x5f);
            let mut chip = SimNor::new(vec![0xffu8; SIZE], params(sfdp, busy));
            let mut model = vec![0xffu8; SIZE];
            {
                let mut nor = SpiNor::new(Wire(&mut chip), SIZE).unwrap();
                assert_eq!(nor.geometry().size, SIZE);
                assert_eq!(nor.jedec_id(), [0xef, 0x40, 0x16]);
                for _ in 0..1000 {
                    let at = rng.below(SIZE as u64) as usize;
                    match rng.below(3) {
                        0 => {
                            let length = (rng.below(700) as usize + 1).min(SIZE - at);
                            let data: Vec<u8> = (0..length).map(|_| rng.next() as u8).collect();
                            nor.write(at, &data).unwrap();
                            for (slot, byte) in model[at..].iter_mut().zip(&data) {
                                *slot &= byte;
                            }
                        }
                        1 => {
                            let start = at / SECTOR_SIZE * SECTOR_SIZE;
                            nor.erase(start, SECTOR_SIZE).unwrap();
                            model[start..start + SECTOR_SIZE].fill(0xff);
                        }
                        _ => {
                            let length = (rng.below(700) as usize + 1).min(SIZE - at);
                            let mut back = vec![0; length];
                            nor.read(at, &mut back).unwrap();
                            assert_eq!(back, model[at..at + length]);
                        }
                    }
                }
            }
            assert_eq!(chip.memory(), &model[..]);
            assert_eq!(chip.wraps(), 0);
            assert_eq!(chip.rejected(), 0, "it asked for something it wasn't allowed");
        }
    }
}
