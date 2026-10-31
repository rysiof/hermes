//! SPI NOR flash, as nearly all chips speak it: JEDEC commands, with geometry read from the chip
//! itself through SFDP (JESD216) where it has that. It only needs something that can run one
//! SPI transaction, so it works on any SPI controller.

use super::{Flash, FlashGeometry, StorageError, check_range};

const CMD_WRITE_ENABLE: u8 = 0x06;
const CMD_READ_STATUS: u8 = 0x05;
const CMD_READ: u8 = 0x03;
const CMD_READ_4B: u8 = 0x13;
const CMD_PAGE_PROGRAM: u8 = 0x02;
const CMD_PAGE_PROGRAM_4B: u8 = 0x12;
const CMD_SECTOR_ERASE: u8 = 0x20;
const CMD_SECTOR_ERASE_4B: u8 = 0x21;
const CMD_READ_ID: u8 = 0x9f;
const CMD_READ_SFDP: u8 = 0x5a;
const STATUS_BUSY: u8 = 1;

const PAGE_SIZE: usize = 256;
const SECTOR_SIZE: usize = 4096;
const FOUR_BYTE_THRESHOLD: usize = 16 * 1024 * 1024;
const SFDP_SIGNATURE: u32 = 0x5044_4653;

/// One SPI transaction: chip select goes active, `command` goes out, then each byte of `out` or
/// into `input`, and chip select goes inactive again.
pub trait SpiBus {
    fn transfer(&mut self, command: &[u8], out: &[u8], input: &mut [u8]) -> Result<(), StorageError>;
}

/// How many status polls an operation gets. Chip erases aren't used, so this is generous.
const BUSY_POLLS: usize = 10_000_000;

pub struct SpiNor<B: SpiBus> {
    bus: B,
    size: usize,
    id: [u8; 3],
}

impl<B: SpiBus> SpiNor<B> {
    /// Identifies the chip. `fallback_size` is used if it has no SFDP tables to say.
    pub fn new(mut bus: B, fallback_size: usize) -> Result<Self, StorageError> {
        let mut id = [0; 3];
        bus.transfer(&[CMD_READ_ID], &[], &mut id)?;
        if id == [0; 3] || id == [0xff; 3] {
            return Err(StorageError::NoDevice);
        }
        let size = read_sfdp_size(&mut bus)?.unwrap_or(fallback_size);
        if size == 0 || !size.is_multiple_of(SECTOR_SIZE) {
            return Err(StorageError::Unsupported);
        }
        Ok(Self { bus, size, id })
    }

    /// Manufacturer, memory type and capacity, as the chip reports them.
    pub fn jedec_id(&self) -> [u8; 3] {
        self.id
    }

    fn command_with_address(&self, short: u8, long: u8, at: usize, out: &mut [u8; 5]) -> usize {
        let at = at as u32;
        if self.size > FOUR_BYTE_THRESHOLD {
            *out = [long, (at >> 24) as u8, (at >> 16) as u8, (at >> 8) as u8, at as u8];
            5
        } else {
            *out = [short, (at >> 16) as u8, (at >> 8) as u8, at as u8, 0];
            4
        }
    }

    fn wait_ready(&mut self) -> Result<(), StorageError> {
        for _ in 0..BUSY_POLLS {
            let mut status = [0];
            self.bus.transfer(&[CMD_READ_STATUS], &[], &mut status)?;
            if status[0] & STATUS_BUSY == 0 {
                return Ok(());
            }
        }
        Err(StorageError::Timeout)
    }
}

/// Reads the flash density out of the JESD216 basic parameter table, if the chip has one.
fn read_sfdp_size<B: SpiBus>(bus: &mut B) -> Result<Option<usize>, StorageError> {
    let mut header = [0; 16];
    bus.transfer(&[CMD_READ_SFDP, 0, 0, 0, 0], &[], &mut header)?;
    if u32::from_le_bytes([header[0], header[1], header[2], header[3]]) != SFDP_SIGNATURE {
        return Ok(None);
    }
    // The first parameter header always describes the basic table.
    let table = u32::from_le_bytes([header[12], header[13], header[14], 0]);
    let mut density = [0; 4];
    let address = table + 4;
    let command = [
        CMD_READ_SFDP,
        (address >> 16) as u8,
        (address >> 8) as u8,
        address as u8,
        0,
    ];
    bus.transfer(&command, &[], &mut density)?;
    let density = u32::from_le_bytes(density);
    // In bits, less one, or a power of two if the top bit is set.
    let bits: u64 = if density & 0x8000_0000 != 0 {
        1u64.checked_shl(density & 0x7fff_ffff)
            .ok_or(StorageError::Unsupported)?
    } else {
        u64::from(density) + 1
    };
    usize::try_from(bits / 8)
        .map(Some)
        .map_err(|_| StorageError::Unsupported)
}

impl<B: SpiBus> Flash for SpiNor<B> {
    fn geometry(&self) -> FlashGeometry {
        FlashGeometry {
            size: self.size,
            erase_size: SECTOR_SIZE,
            write_size: 1,
        }
    }

    fn read(&mut self, offset: usize, buffer: &mut [u8]) -> Result<(), StorageError> {
        check_range(offset, buffer.len(), self.size)?;
        let mut command = [0; 5];
        let length = self.command_with_address(CMD_READ, CMD_READ_4B, offset, &mut command);
        self.bus.transfer(&command[..length], &[], buffer)
    }

    fn write(&mut self, offset: usize, data: &[u8]) -> Result<(), StorageError> {
        check_range(offset, data.len(), self.size)?;
        let mut at = offset;
        let mut rest = data;
        while !rest.is_empty() {
            // A program wraps around within its page, so it must never cross one.
            let room = PAGE_SIZE - at % PAGE_SIZE;
            let (chunk, after) = rest.split_at(room.min(rest.len()));
            self.bus.transfer(&[CMD_WRITE_ENABLE], &[], &mut [])?;
            let mut command = [0; 5];
            let length = self.command_with_address(CMD_PAGE_PROGRAM, CMD_PAGE_PROGRAM_4B, at, &mut command);
            self.bus.transfer(&command[..length], chunk, &mut [])?;
            self.wait_ready()?;
            at += chunk.len();
            rest = after;
        }
        Ok(())
    }

    fn erase(&mut self, offset: usize, length: usize) -> Result<(), StorageError> {
        check_range(offset, length, self.size)?;
        if !offset.is_multiple_of(SECTOR_SIZE) || !length.is_multiple_of(SECTOR_SIZE) {
            return Err(StorageError::Misaligned);
        }
        for at in (offset..offset + length).step_by(SECTOR_SIZE) {
            self.bus.transfer(&[CMD_WRITE_ENABLE], &[], &mut [])?;
            let mut command = [0; 5];
            let bytes = self.command_with_address(CMD_SECTOR_ERASE, CMD_SECTOR_ERASE_4B, at, &mut command);
            self.bus.transfer(&command[..bytes], &[], &mut [])?;
            self.wait_ready()?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec;
    use std::vec::Vec;

    /// A chip as the JEDEC commands describe it, written from the standard's point of view.
    struct Chip {
        memory: Vec<u8>,
        write_enabled: bool,
        busy_polls: usize,
        sfdp: bool,
        stuck_busy: bool,
        page_crossings: usize,
    }

    impl Chip {
        fn new(size: usize, sfdp: bool) -> Self {
            Self {
                memory: vec![0xff; size],
                write_enabled: false,
                busy_polls: 0,
                sfdp,
                stuck_busy: false,
                page_crossings: 0,
            }
        }

        fn address(&self, command: &[u8]) -> usize {
            command[1..].iter().fold(0, |sum, byte| sum << 8 | *byte as usize)
        }
    }

    impl SpiBus for &mut Chip {
        fn transfer(&mut self, command: &[u8], out: &[u8], input: &mut [u8]) -> Result<(), StorageError> {
            let bits = (self.memory.len() * 8 - 1) as u32;
            match command[0] {
                CMD_READ_ID => input.copy_from_slice(&[0x20, 0xba, 0x18]),
                CMD_READ_STATUS => {
                    input[0] = u8::from(self.busy_polls > 0 || self.stuck_busy);
                    self.busy_polls = self.busy_polls.saturating_sub(1);
                }
                CMD_WRITE_ENABLE => self.write_enabled = true,
                CMD_READ_SFDP => {
                    let at = (command[1] as usize) << 16 | (command[2] as usize) << 8 | command[3] as usize;
                    if !self.sfdp {
                        input.fill(0xff);
                    } else if at == 0 {
                        input.copy_from_slice(&[b'S', b'F', b'D', b'P', 0, 1, 0, 0xff, 0, 0, 1, 9, 0x30, 0, 0, 0xff]);
                    } else {
                        assert_eq!(at, 0x34, "density is the second word of the table");
                        input.copy_from_slice(&bits.to_le_bytes());
                    }
                }
                CMD_READ | CMD_READ_4B => {
                    let at = self.address(command);
                    input.copy_from_slice(&self.memory[at..at + input.len()]);
                }
                CMD_PAGE_PROGRAM | CMD_PAGE_PROGRAM_4B => {
                    assert!(self.write_enabled, "program without write enable is ignored by chips");
                    self.write_enabled = false;
                    let at = self.address(command);
                    if at / PAGE_SIZE != (at + out.len() - 1) / PAGE_SIZE {
                        self.page_crossings += 1;
                    }
                    for (index, byte) in out.iter().enumerate() {
                        self.memory[at + index] &= byte;
                    }
                    self.busy_polls = 3;
                }
                CMD_SECTOR_ERASE | CMD_SECTOR_ERASE_4B => {
                    assert!(self.write_enabled);
                    self.write_enabled = false;
                    let at = self.address(command);
                    self.memory[at..at + SECTOR_SIZE].fill(0xff);
                    self.busy_polls = 5;
                }
                other => panic!("unexpected command {other:#x}"),
            }
            Ok(())
        }
    }

    #[test]
    fn geometry_comes_from_the_chip_when_it_can() {
        let mut chip = Chip::new(1024 * 1024, true);
        let nor = SpiNor::new(&mut chip, 4096).unwrap();
        assert_eq!(nor.geometry().size, 1024 * 1024);
        assert_eq!(nor.jedec_id(), [0x20, 0xba, 0x18]);
    }

    #[test]
    fn without_sfdp_the_given_size_is_used() {
        let mut chip = Chip::new(1024 * 1024, false);
        let nor = SpiNor::new(&mut chip, 512 * 1024).unwrap();
        assert_eq!(nor.geometry().size, 512 * 1024);
    }

    #[test]
    fn nothing_answering_is_reported() {
        struct Absent;
        impl SpiBus for Absent {
            fn transfer(&mut self, _: &[u8], _: &[u8], input: &mut [u8]) -> Result<(), StorageError> {
                input.fill(0xff);
                Ok(())
            }
        }
        assert_eq!(SpiNor::new(Absent, 4096).err(), Some(StorageError::NoDevice));
    }

    #[test]
    fn a_write_across_pages_is_split_and_reads_back() {
        let mut chip = Chip::new(1024 * 1024, true);
        let data: Vec<u8> = (0..1000).map(|i| i as u8).collect();
        {
            let mut nor = SpiNor::new(&mut chip, 0).unwrap();
            nor.write(200, &data).unwrap();
            let mut back = vec![0; 1000];
            nor.read(200, &mut back).unwrap();
            assert_eq!(back, data);
        }
        assert_eq!(chip.page_crossings, 0, "a program must never cross a page");
    }

    #[test]
    fn erase_sets_exactly_the_sectors_asked_for() {
        let mut chip = Chip::new(1024 * 1024, true);
        {
            let mut nor = SpiNor::new(&mut chip, 0).unwrap();
            nor.write(0, &[0; 16]).unwrap();
            nor.write(SECTOR_SIZE, &[0; 16]).unwrap();
            nor.erase(0, SECTOR_SIZE).unwrap();
            assert_eq!(nor.erase(1, SECTOR_SIZE), Err(StorageError::Misaligned));
        }
        assert_eq!(chip.memory[0], 0xff);
        assert_eq!(chip.memory[SECTOR_SIZE], 0);
    }

    #[test]
    fn big_chips_use_four_byte_addresses() {
        let mut chip = Chip::new(32 * 1024 * 1024, true);
        {
            let mut nor = SpiNor::new(&mut chip, 0).unwrap();
            nor.write(20 * 1024 * 1024, &[0x12, 0x34]).unwrap();
            let mut back = [0; 2];
            nor.read(20 * 1024 * 1024, &mut back).unwrap();
            assert_eq!(back, [0x12, 0x34]);
        }
        assert_eq!(chip.memory[20 * 1024 * 1024], 0x12);
    }

    #[test]
    fn requests_past_the_end_never_reach_the_chip() {
        let mut chip = Chip::new(1024 * 1024, true);
        let mut nor = SpiNor::new(&mut chip, 0).unwrap();
        assert_eq!(nor.read(1024 * 1024, &mut [0]), Err(StorageError::OutOfRange));
        assert_eq!(nor.write(usize::MAX, &[0, 0]), Err(StorageError::OutOfRange));
        assert_eq!(nor.erase(1024 * 1024, SECTOR_SIZE), Err(StorageError::OutOfRange));
    }
}
