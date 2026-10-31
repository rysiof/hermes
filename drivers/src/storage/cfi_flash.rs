//! Parallel NOR flash speaking CFI's Intel command set, as on the QEMU `virt` machines and many
//! real boards. Zephyr's equivalent is `flash_intel_pflash_cfi01`.
//!
//! The bus is 32 bits wide, made up of `chips` chips side by side, as the devicetree says. A
//! command goes to all of them, repeated across the word. Commands are by memory write and take
//! the device out of reading as memory, so it's put back after each operation, and interrupts
//! don't touch it meanwhile because nothing else uses it.

use hermes_dt::labels::pflash as node;
use hermes_kcore::storage::{Flash, FlashGeometry, StorageError, check_range};

const BASE: usize = node::REG_ADDR;
const SIZE: usize = node::REG_SIZE;
const ERASE_SIZE: usize = node::ERASE_BLOCK_SIZE as usize;
const WORD: usize = 4;

const CHIPS: usize = node::CHIPS as usize;

const _: () = assert!(CHIPS == 1 || CHIPS == 2, "a 32-bit bus of one or two chips");

/// A command, or a count, as every chip on the bus needs to see it.
const fn both_chips(command: u32) -> u32 {
    if CHIPS == 2 { command | command << 16 } else { command }
}

const READ_ARRAY: u32 = both_chips(0xff);
const READ_QUERY: u32 = both_chips(0x98);
const READ_STATUS: u32 = both_chips(0x70);
const CLEAR_STATUS: u32 = both_chips(0x50);
const WORD_PROGRAM: u32 = both_chips(0x40);
const BLOCK_ERASE: u32 = both_chips(0x20);
const CONFIRM: u32 = both_chips(0xd0);
const READY: u32 = both_chips(0x80);
const ANY_ERROR: u32 = both_chips(0x3a);

const QUERY_INDEX: usize = 0x55 * WORD;
const QUERY_STRING_AT: usize = 0x10 * WORD;
const POLLS: usize = 50_000_000;

fn write_word(offset: usize, value: u32) {
    // SAFETY: inside the flash the devicetree gives, which is mapped as device memory.
    unsafe { ((BASE + offset) as *mut u32).write_volatile(value) }
}

fn read_word(offset: usize) -> u32 {
    // SAFETY: as in `write_word`.
    unsafe { ((BASE + offset) as *const u32).read_volatile() }
}

/// The flash device. Only one should exist.
pub struct CfiFlash;

impl CfiFlash {
    /// Checks there's a CFI flash where the devicetree says.
    pub fn probe() -> Result<Self, StorageError> {
        write_word(QUERY_INDEX, READ_QUERY);
        let found = [0, 1, 2].map(|index| read_word(QUERY_STRING_AT + index * WORD) & 0xff);
        write_word(0, READ_ARRAY);
        if found == [u32::from(b'Q'), u32::from(b'R'), u32::from(b'Y')] {
            Ok(Self)
        } else {
            Err(StorageError::NoDevice)
        }
    }

    fn wait_ready(&mut self, offset: usize) -> Result<(), StorageError> {
        for _ in 0..POLLS {
            write_word(offset, READ_STATUS);
            let status = read_word(offset);
            if status & READY == READY {
                let result = if status & ANY_ERROR != 0 {
                    write_word(offset, CLEAR_STATUS);
                    Err(StorageError::Device)
                } else {
                    Ok(())
                };
                write_word(offset, READ_ARRAY);
                return result;
            }
        }
        write_word(offset, READ_ARRAY);
        Err(StorageError::Timeout)
    }
}

impl Flash for CfiFlash {
    fn geometry(&self) -> FlashGeometry {
        FlashGeometry {
            size: SIZE,
            erase_size: ERASE_SIZE,
            write_size: WORD,
        }
    }

    fn read(&mut self, offset: usize, buffer: &mut [u8]) -> Result<(), StorageError> {
        check_range(offset, buffer.len(), SIZE)?;
        for (index, byte) in buffer.iter_mut().enumerate() {
            // SAFETY: in range, as just checked, and in read-array mode between operations.
            *byte = unsafe { ((BASE + offset + index) as *const u8).read_volatile() };
        }
        Ok(())
    }

    fn write(&mut self, offset: usize, data: &[u8]) -> Result<(), StorageError> {
        check_range(offset, data.len(), SIZE)?;
        if !offset.is_multiple_of(WORD) || !data.len().is_multiple_of(WORD) {
            return Err(StorageError::Misaligned);
        }
        // A word at a time, which all such chips can do. Their write buffers would be faster.
        for (index, word) in data.as_chunks::<WORD>().0.iter().enumerate() {
            let at = offset + index * WORD;
            write_word(at, WORD_PROGRAM);
            write_word(at, u32::from_le_bytes(*word));
            self.wait_ready(at)?;
        }
        Ok(())
    }

    fn erase(&mut self, offset: usize, length: usize) -> Result<(), StorageError> {
        check_range(offset, length, SIZE)?;
        if !offset.is_multiple_of(ERASE_SIZE) || !length.is_multiple_of(ERASE_SIZE) {
            return Err(StorageError::Misaligned);
        }
        for at in (offset..offset + length).step_by(ERASE_SIZE) {
            write_word(at, BLOCK_ERASE);
            write_word(at, CONFIRM);
            self.wait_ready(at)?;
        }
        Ok(())
    }
}
