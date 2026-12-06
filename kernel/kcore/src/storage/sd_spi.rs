//! SD cards in SPI mode, as Zephyr's `sdhc_spi` with its SD stack: a card on an SPI bus with a chip select,
//! spoken to in commands of six bytes with a CRC7, answered by R1, R2, R3 or R7, and blocks of data between
//! a start token and a CRC16. What kind of card it is and how big comes out as in SD bus mode, so the CSD is
//! read by [`sdmmc`](super::sdmmc)'s rules into its [`CardKind`].
//!
//! CRCs are on: every command carries its CRC7 and every block written its CRC16, CMD59 asks the card to
//! check them, and every block read has its CRC16 checked here, and is read again if it's wrong.

use super::sdmmc::{CardKind, sd_sectors};
use super::{BlockDevice, SECTOR_SIZE, StorageError, check_sectors};

/// An SPI bus with one card on it.
pub trait SdSpiBus {
    /// Moves the card's chip select.
    fn select(&mut self, selected: bool) -> Result<(), StorageError>;
    /// Sends each byte of `data`, replacing it with what came back at the same time.
    fn exchange(&mut self, data: &mut [u8]) -> Result<(), StorageError>;
    /// Moves to this clock, in hertz, or below it.
    fn set_clock(&mut self, hz: u32) -> Result<(), StorageError>;
}

const CMD_GO_IDLE: u8 = 0;
const CMD_SEND_IF_COND: u8 = 8;
const CMD_SEND_CSD: u8 = 9;
const CMD_SEND_STATUS: u8 = 13;
const CMD_SET_BLOCKLEN: u8 = 16;
const CMD_READ_SINGLE: u8 = 17;
const CMD_WRITE_SINGLE: u8 = 24;
const CMD_APP: u8 = 55;
const CMD_READ_OCR: u8 = 58;
const CMD_CRC_ON_OFF: u8 = 59;
const ACMD_SD_SEND_OP_COND: u8 = 41;

/// R1's bits: in idle state, and every error.
pub const R1_IDLE: u8 = 1 << 0;
pub const R1_ILLEGAL_COMMAND: u8 = 1 << 2;
pub const R1_CRC_ERROR: u8 = 1 << 3;
const R1_ERRORS: u8 = 0x7e;

pub const TOKEN_START: u8 = 0xfe;
/// A data response token's status, in its bits 1 to 3: accepted, refused for its CRC, or a write error.
pub const DATA_ACCEPTED: u8 = 0b010;
pub const DATA_CRC_ERROR: u8 = 0b101;

const IF_COND_CHECK: u32 = 0x1aa;
const OCR_HIGH_CAPACITY: u32 = 1 << 30;
const OCR_POWERED_UP: u32 = 1 << 31;
const IDENTIFY_CLOCK_HZ: u32 = 400_000;
const TRANSFER_CLOCK_HZ: u32 = 20_000_000;
/// Bytes a response may take to come: Ncr is 8 at most.
const RESPONSE_BYTES: usize = 8;
/// Bytes to wait for a data token, or for a card to stop being busy. At the slowest clock this is well over
/// the 100 ms a read may take and the 250 ms of a write, and on QEMU it's seldom more than one.
const TOKEN_BYTES: usize = 100_000;
const BUSY_BYTES: usize = 1_000_000;
/// How many times ACMD41 is sent before the card's given up on: the standard allows a second.
const OP_COND_POLLS: usize = 100_000;
/// How many times a block that comes with the wrong CRC is read again.
const READ_RETRIES: usize = 3;

/// The CRC7 of a command's first five bytes, as it's sent: shifted left with the end bit.
pub fn crc7(bytes: &[u8]) -> u8 {
    let mut crc = 0u8;
    for byte in bytes {
        for bit in (0..8).rev() {
            let incoming = byte >> bit & 1;
            let top = crc >> 6 & 1;
            crc = crc << 1 & 0x7f;
            if incoming ^ top != 0 {
                crc ^= 0x09;
            }
        }
    }
    crc << 1 | 1
}

/// The CRC16 of a block: CCITT's polynomial, from zero.
pub fn crc16(bytes: &[u8]) -> u16 {
    let mut crc = 0u16;
    for byte in bytes {
        crc ^= u16::from(*byte) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 { crc << 1 ^ 0x1021 } else { crc << 1 };
        }
    }
    crc
}

/// A command as it goes out.
pub fn frame(index: u8, argument: u32) -> [u8; 6] {
    let a = argument.to_be_bytes();
    let mut frame = [0x40 | index, a[0], a[1], a[2], a[3], 0];
    frame[5] = crc7(&frame[..5]);
    frame
}

/// An identified card, ready for use.
pub struct SpiCard<B: SdSpiBus> {
    bus: B,
    kind: CardKind,
    sectors: u64,
    /// Blocks read again for a CRC that didn't match.
    retries: u32,
}

impl<B: SdSpiBus> SpiCard<B> {
    /// Puts the card in SPI mode, and finds out what it is.
    pub fn new(mut bus: B) -> Result<Self, StorageError> {
        bus.set_clock(IDENTIFY_CLOCK_HZ)?;
        // At least 74 clocks with the card not selected, for it to wake up.
        bus.select(false)?;
        bus.exchange(&mut [0xff; 10])?;
        let mut card = Self {
            bus,
            kind: CardKind::SdStandard,
            sectors: 0,
            retries: 0,
        };
        let r1 = match card.command(CMD_GO_IDLE, 0, 0) {
            Ok((r1, _)) => r1,
            // Nothing answering is no card.
            Err(StorageError::Timeout) => return Err(StorageError::NoDevice),
            Err(error) => return Err(error),
        };
        // A card going idle says so, but QEMU's says it's idle by R1 only after it's been in that state for a
        // command, so only an error is taken as no card.
        if r1 & R1_ERRORS != 0 {
            return Err(StorageError::NoDevice);
        }
        // Only cards from version 2 on answer this, and only they can be high capacity.
        let (r1, echo) = card.command(CMD_SEND_IF_COND, IF_COND_CHECK, 4)?;
        let version_2 = r1 & R1_ILLEGAL_COMMAND == 0;
        if version_2 && echo & 0xfff != IF_COND_CHECK {
            return Err(StorageError::Device);
        }
        card.checked(CMD_CRC_ON_OFF, 1, 0)?;
        let argument = if version_2 { OCR_HIGH_CAPACITY } else { 0 };
        // Out of idle by ACMD41's R1, and powered up by the OCR's busy bit, which is what QEMU's card says it
        // by: its R1 doesn't always say idle when it is.
        let mut ocr = None;
        for _ in 0..OP_COND_POLLS {
            card.checked(CMD_APP, 0, 0)?;
            if card.checked(ACMD_SD_SEND_OP_COND, argument, 0)?.0 & R1_IDLE == 0 {
                let register = card.checked(CMD_READ_OCR, 0, 4)?.1;
                if register & OCR_POWERED_UP != 0 {
                    ocr = Some(register);
                    break;
                }
            }
        }
        let ocr = ocr.ok_or(StorageError::Timeout)?;
        let high = version_2 && ocr & OCR_HIGH_CAPACITY != 0;
        card.kind = if high { CardKind::SdHigh } else { CardKind::SdStandard };
        card.bus.set_clock(TRANSFER_CLOCK_HZ)?;
        let mut csd = [0u8; 16];
        card.checked(CMD_SEND_CSD, 0, 0)?;
        if !card.read_data(&mut csd)? {
            return Err(StorageError::Device);
        }
        // The card's 128 bits, with [0] the lowest 32 of them, as sdmmc has them.
        let words = [12, 8, 4, 0].map(|at| u32::from_be_bytes([csd[at], csd[at + 1], csd[at + 2], csd[at + 3]]));
        card.sectors = sd_sectors(&words)?;
        if !high {
            card.checked(CMD_SET_BLOCKLEN, SECTOR_SIZE as u32, 0)?;
        }
        Ok(card)
    }

    pub fn kind(&self) -> CardKind {
        self.kind
    }

    /// Blocks read again for a CRC that didn't match.
    pub fn retries(&self) -> u32 {
        self.retries
    }

    /// Sends a command, with the card selected, and takes R1 and the `extra` bytes after it, as a
    /// big-endian number: 4 for R3 and R7, 1 for R2. The card's left selected.
    fn command(&mut self, index: u8, argument: u32, extra: usize) -> Result<(u8, u32), StorageError> {
        self.bus.select(true)?;
        // A byte between commands, which a card that's still busy holds low.
        self.wait_not_busy()?;
        let mut out = frame(index, argument);
        self.bus.exchange(&mut out)?;
        let mut r1 = 0xff;
        for _ in 0..RESPONSE_BYTES {
            let mut byte = [0xff];
            self.bus.exchange(&mut byte)?;
            if byte[0] & 0x80 == 0 {
                r1 = byte[0];
                break;
            }
        }
        if r1 & 0x80 != 0 {
            self.release()?;
            return Err(StorageError::Timeout);
        }
        let mut rest = [0xff; 4];
        self.bus.exchange(&mut rest[..extra])?;
        let value = rest[..extra]
            .iter()
            .fold(0u32, |value, byte| value << 8 | u32::from(*byte));
        Ok((r1, value))
    }

    /// As `command`, with any error R1 has an error here.
    fn checked(&mut self, index: u8, argument: u32, extra: usize) -> Result<(u8, u32), StorageError> {
        let (r1, value) = self.command(index, argument, extra)?;
        if r1 & R1_ERRORS != 0 {
            self.release()?;
            return Err(StorageError::Device);
        }
        Ok((r1, value))
    }

    /// Lets the card go, with a byte after for it to let go of the bus.
    fn release(&mut self) -> Result<(), StorageError> {
        self.bus.select(false)?;
        self.bus.exchange(&mut [0xff])
    }

    fn wait_not_busy(&mut self) -> Result<(), StorageError> {
        for _ in 0..BUSY_BYTES {
            let mut byte = [0xff];
            self.bus.exchange(&mut byte)?;
            if byte[0] == 0xff {
                return Ok(());
            }
        }
        Err(StorageError::Timeout)
    }

    /// Takes a block after its start token, and its CRC16: whether that matched.
    fn read_data(&mut self, buffer: &mut [u8]) -> Result<bool, StorageError> {
        let mut token = 0xff;
        for _ in 0..TOKEN_BYTES {
            let mut byte = [0xff];
            self.bus.exchange(&mut byte)?;
            if byte[0] != 0xff {
                token = byte[0];
                break;
            }
        }
        if token != TOKEN_START {
            self.release()?;
            // An error token is a nibble of what went wrong, and nothing at all is a card that's gone.
            return Err(if token == 0xff {
                StorageError::Timeout
            } else {
                StorageError::Device
            });
        }
        buffer.fill(0xff);
        self.bus.exchange(buffer)?;
        let mut crc = [0xff; 2];
        self.bus.exchange(&mut crc)?;
        self.release()?;
        Ok(u16::from_be_bytes(crc) == crc16(buffer))
    }

    fn address(&self, sector: u64) -> Result<u32, StorageError> {
        let address = match self.kind {
            CardKind::SdHigh => sector,
            _ => sector * SECTOR_SIZE as u64,
        };
        u32::try_from(address).map_err(|_| StorageError::OutOfRange)
    }

    fn read_block(&mut self, address: u32, block: &mut [u8]) -> Result<(), StorageError> {
        let mut tries = 0;
        loop {
            self.checked(CMD_READ_SINGLE, address, 0)?;
            if self.read_data(block)? {
                return Ok(());
            }
            if tries == READ_RETRIES {
                return Err(StorageError::Device);
            }
            tries += 1;
            self.retries += 1;
        }
    }

    fn write_block(&mut self, address: u32, block: &[u8]) -> Result<(), StorageError> {
        self.checked(CMD_WRITE_SINGLE, address, 0)?;
        // A byte's gap, then the token, the block and its CRC.
        let mut start = [0xff, TOKEN_START];
        self.bus.exchange(&mut start)?;
        let mut data = [0u8; SECTOR_SIZE];
        data.copy_from_slice(block);
        self.bus.exchange(&mut data)?;
        let mut crc = crc16(block).to_be_bytes();
        self.bus.exchange(&mut crc)?;
        let mut response = 0xff;
        for _ in 0..RESPONSE_BYTES {
            let mut byte = [0xff];
            self.bus.exchange(&mut byte)?;
            if byte[0] & 0x11 == 0x01 {
                response = byte[0];
                break;
            }
        }
        if response == 0xff {
            self.release()?;
            return Err(StorageError::Timeout);
        }
        if response >> 1 & 0b111 != DATA_ACCEPTED {
            self.release()?;
            return Err(StorageError::Device);
        }
        // Busy while it programs, then whether that worked.
        self.wait_not_busy()?;
        let (r1, status) = self.command(CMD_SEND_STATUS, 0, 1)?;
        self.release()?;
        if r1 & R1_ERRORS != 0 || status != 0 {
            return Err(StorageError::Device);
        }
        Ok(())
    }
}

impl<B: SdSpiBus> BlockDevice for SpiCard<B> {
    fn sector_count(&self) -> u64 {
        self.sectors
    }

    fn read(&mut self, sector: u64, buffer: &mut [u8]) -> Result<(), StorageError> {
        check_sectors(sector, buffer.len(), self.sectors)?;
        for (index, block) in buffer.chunks_mut(SECTOR_SIZE).enumerate() {
            let address = self.address(sector + index as u64)?;
            self.read_block(address, block)?;
        }
        Ok(())
    }

    fn write(&mut self, sector: u64, data: &[u8]) -> Result<(), StorageError> {
        check_sectors(sector, data.len(), self.sectors)?;
        for (index, block) in data.chunks(SECTOR_SIZE).enumerate() {
            let address = self.address(sector + index as u64)?;
            self.write_block(address, block)?;
        }
        Ok(())
    }

    fn flush(&mut self) -> Result<(), StorageError> {
        // Every write above has already been waited for.
        Ok(())
    }
}

#[cfg(test)]
#[path = "sd_spi_tests.rs"]
mod tests;
