//! SD cards and eMMC: the card protocol, on any host controller that can send a command and move
//! a block. Both kinds of card look the same from above, as a [`BlockDevice`].
//!
//! Transfers are one block per command. Real cards would be faster with multi-block commands,
//! but this works on all of them and keeps a host's job small.

use super::{BlockDevice, SECTOR_SIZE, StorageError, check_sectors};

/// What kind of answer a command gets.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Response {
    None,
    /// 32 bits, with a checksum, as most commands get.
    Short,
    /// As `Short`, then the card signals busy on the data line until it's finished.
    ShortBusy,
    /// 32 bits with no meaningful checksum, as the operating condition commands get.
    ShortNoCrc,
    /// 136 bits: the card's identity or its characteristics.
    Long,
}

/// A host controller. Long responses are the card's 128 bits, with `[0]` the lowest 32 of them
/// and the checksum byte zero, whatever the controller did with it.
pub trait SdHost {
    /// True if a card is in the slot. Fixed eMMC just says yes.
    fn card_present(&mut self) -> bool;
    /// Brings the controller up, with the card powered and clocked slowly enough to identify.
    fn init(&mut self) -> Result<(), StorageError>;
    /// Moves to the transfer clock, in hertz, once the card has been identified.
    fn set_clock(&mut self, hz: u32) -> Result<(), StorageError>;
    fn command(&mut self, index: u8, argument: u32, response: Response) -> Result<[u32; 4], StorageError>;
    /// Sends a command that reads one block of `buffer.len()` bytes.
    fn read_block(&mut self, index: u8, argument: u32, buffer: &mut [u8]) -> Result<u32, StorageError>;
    /// Sends a command that writes one block.
    fn write_block(&mut self, index: u8, argument: u32, data: &[u8]) -> Result<u32, StorageError>;
}

/// What sort of card it turned out to be.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CardKind {
    /// Standard capacity SD: up to 2 GiB, addressed by byte.
    SdStandard,
    /// High capacity SD: addressed by sector.
    SdHigh,
    /// eMMC or MMC.
    Mmc,
}

const CMD_GO_IDLE: u8 = 0;
const CMD_MMC_SEND_OP_COND: u8 = 1;
const CMD_ALL_SEND_CID: u8 = 2;
const CMD_SET_RELATIVE_ADDR: u8 = 3;
const CMD_SELECT: u8 = 7;
const CMD_SEND_IF_COND: u8 = 8;
const CMD_MMC_SEND_EXT_CSD: u8 = 8;
const CMD_SEND_CSD: u8 = 9;
const CMD_SEND_STATUS: u8 = 13;
const CMD_SET_BLOCKLEN: u8 = 16;
const CMD_READ_SINGLE: u8 = 17;
const CMD_WRITE_SINGLE: u8 = 24;
const CMD_APP: u8 = 55;
const ACMD_SD_SEND_OP_COND: u8 = 41;

const IF_COND_CHECK: u32 = 0x1aa;
/// 3.2-3.4 V, which every card accepts.
const VOLTAGE_WINDOW: u32 = 0x00ff_8000;
const OCR_HIGH_CAPACITY: u32 = 1 << 30;
const OCR_READY: u32 = 1 << 31;
/// How many polls a card gets to come out of its power-up. The standard allows a second.
const OP_COND_POLLS: usize = 100_000;
const WRITE_POLLS: usize = 1_000_000;
/// Status bits saying a command or the card has failed.
const STATUS_ERRORS: u32 = 0xfdf9_8008;
const STATUS_READY_FOR_DATA: u32 = 1 << 8;
const TRANSFER_CLOCK_HZ: u32 = 25_000_000;
const MMC_RCA: u16 = 1;
/// Where the sector count is in the eMMC extended CSD.
const EXT_CSD_SEC_COUNT: usize = 212;

/// An identified card, ready for use.
pub struct Card<H: SdHost> {
    host: H,
    kind: CardKind,
    sectors: u64,
    rca: u16,
}

impl<H: SdHost> Card<H> {
    /// Finds out what's in the slot and readies it.
    pub fn new(mut host: H) -> Result<Self, StorageError> {
        if !host.card_present() {
            return Err(StorageError::NoDevice);
        }
        host.init()?;
        host.command(CMD_GO_IDLE, 0, Response::None)?;

        let kind = match identify_sd(&mut host) {
            Ok(kind) => kind,
            // Not answering the SD way means it's the other kind, or nothing.
            Err(StorageError::Timeout | StorageError::Device) => {
                host.command(CMD_GO_IDLE, 0, Response::None)?;
                identify_mmc(&mut host)?
            }
            Err(error) => return Err(error),
        };

        host.command(CMD_ALL_SEND_CID, 0, Response::Long)?;
        let rca = if kind == CardKind::Mmc {
            host.command(CMD_SET_RELATIVE_ADDR, u32::from(MMC_RCA) << 16, Response::Short)?;
            MMC_RCA
        } else {
            (host.command(CMD_SET_RELATIVE_ADDR, 0, Response::Short)?[0] >> 16) as u16
        };
        let csd = host.command(CMD_SEND_CSD, u32::from(rca) << 16, Response::Long)?;
        host.set_clock(TRANSFER_CLOCK_HZ)?;
        host.command(CMD_SELECT, u32::from(rca) << 16, Response::ShortBusy)?;

        let sectors = match kind {
            CardKind::Mmc => mmc_sectors(&mut host, &csd)?,
            _ => sd_sectors(&csd)?,
        };
        if kind != CardKind::SdHigh {
            host.command(CMD_SET_BLOCKLEN, SECTOR_SIZE as u32, Response::Short)?;
        }
        Ok(Self {
            host,
            kind,
            sectors,
            rca,
        })
    }

    pub fn kind(&self) -> CardKind {
        self.kind
    }

    fn address(&self, sector: u64) -> Result<u32, StorageError> {
        let address = match self.kind {
            CardKind::SdStandard => sector * SECTOR_SIZE as u64,
            // eMMC up to 2 GiB is by byte too, but all those over are by sector.
            CardKind::Mmc if self.sectors <= (1 << 22) => sector * SECTOR_SIZE as u64,
            _ => sector,
        };
        u32::try_from(address).map_err(|_| StorageError::OutOfRange)
    }

    /// Waits for a write to reach the card's memory, which takes as long as it takes.
    fn wait_ready(&mut self) -> Result<(), StorageError> {
        for _ in 0..WRITE_POLLS {
            let status = self
                .host
                .command(CMD_SEND_STATUS, u32::from(self.rca) << 16, Response::Short)?[0];
            if status & STATUS_ERRORS != 0 {
                return Err(StorageError::Device);
            }
            if status & STATUS_READY_FOR_DATA != 0 {
                return Ok(());
            }
        }
        Err(StorageError::Timeout)
    }
}

fn identify_sd<H: SdHost>(host: &mut H) -> Result<CardKind, StorageError> {
    // Only cards from version 2 on answer this, and only they can be high capacity.
    let version_2 = match host.command(CMD_SEND_IF_COND, IF_COND_CHECK, Response::Short) {
        Ok(response) if response[0] & 0xfff == IF_COND_CHECK => true,
        Ok(_) => return Err(StorageError::Device),
        Err(StorageError::Timeout) => {
            host.command(CMD_GO_IDLE, 0, Response::None)?;
            false
        }
        Err(error) => return Err(error),
    };
    let argument = VOLTAGE_WINDOW | if version_2 { OCR_HIGH_CAPACITY } else { 0 };
    for _ in 0..OP_COND_POLLS {
        host.command(CMD_APP, 0, Response::Short)?;
        let ocr = host.command(ACMD_SD_SEND_OP_COND, argument, Response::ShortNoCrc)?[0];
        if ocr & OCR_READY != 0 {
            return Ok(if ocr & OCR_HIGH_CAPACITY != 0 {
                CardKind::SdHigh
            } else {
                CardKind::SdStandard
            });
        }
    }
    Err(StorageError::Timeout)
}

fn identify_mmc<H: SdHost>(host: &mut H) -> Result<CardKind, StorageError> {
    for _ in 0..OP_COND_POLLS {
        let ocr = match host.command(
            CMD_MMC_SEND_OP_COND,
            VOLTAGE_WINDOW | OCR_HIGH_CAPACITY,
            Response::ShortNoCrc,
        ) {
            Ok(response) => response[0],
            // Nothing answers either way, despite the slot saying there's a card.
            Err(StorageError::Timeout) => return Err(StorageError::NoDevice),
            Err(error) => return Err(error),
        };
        if ocr & OCR_READY != 0 {
            return Ok(CardKind::Mmc);
        }
    }
    Err(StorageError::Timeout)
}

/// A field of a 128-bit register, by its bit positions as the standards number them.
fn bits(register: &[u32; 4], high: u32, low: u32) -> u32 {
    let mut value = 0u64;
    for bit in (low..=high).rev() {
        value = value << 1 | u64::from(register[bit as usize / 32] >> (bit % 32) & 1);
    }
    value as u32
}

pub(crate) fn sd_sectors(csd: &[u32; 4]) -> Result<u64, StorageError> {
    match bits(csd, 127, 126) {
        0 => Ok(version_1_sectors(csd)),
        1 => Ok((u64::from(bits(csd, 69, 48)) + 1) * 1024),
        _ => Err(StorageError::Unsupported),
    }
}

fn version_1_sectors(csd: &[u32; 4]) -> u64 {
    let size = u64::from(bits(csd, 73, 62)) + 1;
    let multiplier = 1u64 << (bits(csd, 49, 47) + 2);
    let block_length = 1u64 << bits(csd, 83, 80);
    size * multiplier * block_length / SECTOR_SIZE as u64
}

fn mmc_sectors<H: SdHost>(host: &mut H, csd: &[u32; 4]) -> Result<u64, StorageError> {
    // A device over 2 GiB says so with this value, and has its real size in the extended CSD.
    if bits(csd, 73, 62) != 0xfff {
        return Ok(version_1_sectors(csd));
    }
    let mut ext_csd = [0; SECTOR_SIZE];
    host.read_block(CMD_MMC_SEND_EXT_CSD, 0, &mut ext_csd)?;
    let at = EXT_CSD_SEC_COUNT;
    let count = u32::from_le_bytes([ext_csd[at], ext_csd[at + 1], ext_csd[at + 2], ext_csd[at + 3]]);
    if count == 0 {
        return Err(StorageError::Device);
    }
    Ok(u64::from(count))
}

impl<H: SdHost> BlockDevice for Card<H> {
    fn sector_count(&self) -> u64 {
        self.sectors
    }

    fn read(&mut self, sector: u64, buffer: &mut [u8]) -> Result<(), StorageError> {
        check_sectors(sector, buffer.len(), self.sectors)?;
        for (index, block) in buffer.chunks_mut(SECTOR_SIZE).enumerate() {
            let address = self.address(sector + index as u64)?;
            let status = self.host.read_block(CMD_READ_SINGLE, address, block)?;
            if status & STATUS_ERRORS != 0 {
                return Err(StorageError::Device);
            }
        }
        Ok(())
    }

    fn write(&mut self, sector: u64, data: &[u8]) -> Result<(), StorageError> {
        check_sectors(sector, data.len(), self.sectors)?;
        for (index, block) in data.chunks(SECTOR_SIZE).enumerate() {
            let address = self.address(sector + index as u64)?;
            let status = self.host.write_block(CMD_WRITE_SINGLE, address, block)?;
            if status & STATUS_ERRORS != 0 {
                return Err(StorageError::Device);
            }
            self.wait_ready()?;
        }
        Ok(())
    }

    fn flush(&mut self) -> Result<(), StorageError> {
        // Every write above has already been waited for.
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec;
    use std::vec::Vec;

    #[derive(Clone, Copy, PartialEq)]
    enum Model {
        SdV1,
        SdV2High,
        Mmc,
        MmcBig,
    }

    /// A card as the standards describe it, reduced to the commands this code should send.
    struct FakeCard {
        model: Model,
        memory: Vec<u8>,
        selected: bool,
        polls_until_ready: usize,
        fail_status: u32,
        never_ready: bool,
        app_next: bool,
        block_length_set: bool,
    }

    fn make_csd(fields: &[(u32, u32, u32)]) -> [u32; 4] {
        let mut csd = [0; 4];
        for &(high, low, value) in fields {
            for bit in low..=high {
                if value >> (bit - low) & 1 != 0 {
                    csd[bit as usize / 32] |= 1 << (bit % 32);
                }
            }
        }
        csd
    }

    impl FakeCard {
        fn new(model: Model, sectors: usize) -> Self {
            Self {
                model,
                memory: vec![0; sectors * SECTOR_SIZE],
                selected: false,
                polls_until_ready: 3,
                fail_status: 0,
                never_ready: false,
                app_next: false,
                block_length_set: false,
            }
        }

        fn is_sd(&self) -> bool {
            matches!(self.model, Model::SdV1 | Model::SdV2High)
        }

        fn csd(&self) -> [u32; 4] {
            let sectors = self.memory.len() / SECTOR_SIZE;
            match self.model {
                Model::SdV2High => make_csd(&[(127, 126, 1), (69, 48, (sectors / 1024 - 1) as u32)]),
                Model::MmcBig => make_csd(&[(73, 62, 0xfff)]),
                _ => make_csd(&[(83, 80, 9), (73, 62, (sectors / 4 - 1) as u32), (49, 47, 0)]),
            }
        }

        fn offset(&self, argument: u32) -> usize {
            match self.model {
                Model::SdV2High | Model::MmcBig => argument as usize * SECTOR_SIZE,
                _ => {
                    assert!((argument as usize).is_multiple_of(SECTOR_SIZE), "byte addressing");
                    argument as usize
                }
            }
        }
    }

    impl SdHost for &mut FakeCard {
        fn card_present(&mut self) -> bool {
            true
        }

        fn init(&mut self) -> Result<(), StorageError> {
            Ok(())
        }

        fn set_clock(&mut self, _hz: u32) -> Result<(), StorageError> {
            Ok(())
        }

        fn command(&mut self, index: u8, argument: u32, _response: Response) -> Result<[u32; 4], StorageError> {
            let app = core::mem::take(&mut self.app_next);
            let ok = |value| Ok([value, 0, 0, 0]);
            match index {
                CMD_GO_IDLE => {
                    self.selected = false;
                    ok(0)
                }
                CMD_SEND_IF_COND => match self.model {
                    Model::SdV2High => ok(argument),
                    _ => Err(StorageError::Timeout),
                },
                CMD_APP if self.is_sd() => {
                    self.app_next = true;
                    ok(0)
                }
                CMD_APP => Err(StorageError::Timeout),
                ACMD_SD_SEND_OP_COND if app => {
                    if self.never_ready {
                        return ok(0);
                    }
                    if self.polls_until_ready > 0 {
                        self.polls_until_ready -= 1;
                        return ok(0);
                    }
                    let high = self.model == Model::SdV2High && argument & OCR_HIGH_CAPACITY != 0;
                    ok(OCR_READY | if high { OCR_HIGH_CAPACITY } else { 0 })
                }
                CMD_MMC_SEND_OP_COND if !self.is_sd() => {
                    if self.polls_until_ready > 0 {
                        self.polls_until_ready -= 1;
                        return ok(0);
                    }
                    ok(OCR_READY)
                }
                CMD_ALL_SEND_CID => Ok([1, 2, 3, 4]),
                CMD_SET_RELATIVE_ADDR if self.is_sd() => ok(0x1234 << 16),
                CMD_SET_RELATIVE_ADDR => ok(0),
                CMD_SEND_CSD => {
                    let rca = if self.is_sd() { 0x1234 } else { 1 };
                    assert_eq!(argument >> 16, rca, "a card only answers to its own address");
                    Ok(self.csd())
                }
                CMD_SELECT => {
                    self.selected = true;
                    ok(0)
                }
                CMD_SET_BLOCKLEN => {
                    assert_eq!(argument, 512);
                    self.block_length_set = true;
                    ok(0)
                }
                CMD_SEND_STATUS => ok(STATUS_READY_FOR_DATA | self.fail_status),
                _ => Err(StorageError::Timeout),
            }
        }

        fn read_block(&mut self, index: u8, argument: u32, buffer: &mut [u8]) -> Result<u32, StorageError> {
            assert!(self.selected, "data commands need a selected card");
            match index {
                CMD_MMC_SEND_EXT_CSD => {
                    assert!(self.model == Model::MmcBig);
                    let count = (self.memory.len() / SECTOR_SIZE) as u32;
                    buffer[EXT_CSD_SEC_COUNT..EXT_CSD_SEC_COUNT + 4].copy_from_slice(&count.to_le_bytes());
                }
                CMD_READ_SINGLE => {
                    let at = self.offset(argument);
                    buffer.copy_from_slice(&self.memory[at..at + SECTOR_SIZE]);
                }
                _ => panic!("unexpected read {index}"),
            }
            Ok(self.fail_status)
        }

        fn write_block(&mut self, index: u8, argument: u32, data: &[u8]) -> Result<u32, StorageError> {
            assert!(self.selected);
            assert_eq!(index, CMD_WRITE_SINGLE);
            let at = self.offset(argument);
            self.memory[at..at + SECTOR_SIZE].copy_from_slice(data);
            Ok(self.fail_status)
        }
    }

    fn round_trip(card: &mut Card<&mut FakeCard>) {
        let pattern: Vec<u8> = (0..2 * SECTOR_SIZE).map(|i| (i % 251) as u8).collect();
        card.write(5, &pattern).unwrap();
        let mut back = vec![0; 2 * SECTOR_SIZE];
        card.read(5, &mut back).unwrap();
        assert_eq!(back, pattern);
    }

    #[test]
    fn a_high_capacity_sd_card_is_identified_and_addressed_by_sector() {
        let mut fake = FakeCard::new(Model::SdV2High, 2048);
        let mut card = Card::new(&mut fake).unwrap();
        assert_eq!(card.kind(), CardKind::SdHigh);
        assert_eq!(card.sector_count(), 2048);
        round_trip(&mut card);
        drop(card);
        assert!(!fake.block_length_set, "high capacity cards have a fixed block length");
    }

    #[test]
    fn an_old_sd_card_is_identified_and_addressed_by_byte() {
        let mut fake = FakeCard::new(Model::SdV1, 2048);
        let mut card = Card::new(&mut fake).unwrap();
        assert_eq!(card.kind(), CardKind::SdStandard);
        assert_eq!(card.sector_count(), 2048);
        round_trip(&mut card);
        drop(card);
        assert!(fake.block_length_set);
    }

    #[test]
    fn emmc_is_identified_after_failing_as_sd() {
        let mut fake = FakeCard::new(Model::Mmc, 2048);
        let mut card = Card::new(&mut fake).unwrap();
        assert_eq!(card.kind(), CardKind::Mmc);
        assert_eq!(card.sector_count(), 2048);
        round_trip(&mut card);
    }

    #[test]
    fn big_emmc_takes_its_size_from_the_extended_csd() {
        let mut fake = FakeCard::new(Model::MmcBig, 8192);
        let mut card = Card::new(&mut fake).unwrap();
        assert_eq!(card.sector_count(), 8192);
        // The fake only counts as big by what its registers say, so address it by sector here.
        card.sectors = 1 << 23;
        card.write(1, &[9; SECTOR_SIZE]).unwrap();
        assert_eq!(fake.memory[SECTOR_SIZE], 9);
    }

    #[test]
    fn an_empty_slot_is_reported() {
        struct Empty;
        impl SdHost for Empty {
            fn card_present(&mut self) -> bool {
                false
            }
            fn init(&mut self) -> Result<(), StorageError> {
                panic!("nothing to initialize")
            }
            fn set_clock(&mut self, _: u32) -> Result<(), StorageError> {
                Ok(())
            }
            fn command(&mut self, _: u8, _: u32, _: Response) -> Result<[u32; 4], StorageError> {
                Err(StorageError::Timeout)
            }
            fn read_block(&mut self, _: u8, _: u32, _: &mut [u8]) -> Result<u32, StorageError> {
                Err(StorageError::Timeout)
            }
            fn write_block(&mut self, _: u8, _: u32, _: &[u8]) -> Result<u32, StorageError> {
                Err(StorageError::Timeout)
            }
        }
        assert_eq!(Card::new(Empty).err(), Some(StorageError::NoDevice));
    }

    #[test]
    fn a_card_that_never_powers_up_times_out() {
        let mut fake = FakeCard::new(Model::SdV2High, 2048);
        fake.never_ready = true;
        assert!(Card::new(&mut fake).is_err());
    }

    #[test]
    fn a_card_reporting_an_error_fails_the_transfer() {
        let mut fake = FakeCard::new(Model::SdV2High, 2048);
        {
            let mut card = Card::new(&mut fake).unwrap();
            assert_eq!(card.read(10_000, &mut [0; SECTOR_SIZE]), Err(StorageError::OutOfRange));
            assert_eq!(card.read(0, &mut [0; 3]), Err(StorageError::Misaligned));
        }
        fake.fail_status = 1 << 19;
        let mut card = Card::new(&mut fake).unwrap();
        assert_eq!(card.read(0, &mut [0; SECTOR_SIZE]), Err(StorageError::Device));
        assert_eq!(card.write(0, &[0; SECTOR_SIZE]), Err(StorageError::Device));
    }

    #[test]
    fn register_fields_are_numbered_as_the_standards_do() {
        let register = make_csd(&[(127, 126, 1), (69, 48, 0x3abcd), (31, 28, 0xa)]);
        assert_eq!(bits(&register, 127, 126), 1);
        assert_eq!(bits(&register, 69, 48), 0x3abcd);
        assert_eq!(bits(&register, 31, 28), 0xa);
    }
}
