//! Parallel NOR flash speaking CFI's Intel command set, as on the QEMU `virt` machines and many
//! real boards. Zephyr's equivalent is `flash_intel_pflash_cfi01`.
//!
//! The bus is 32 bits wide, made up of `chips` chips side by side, as the devicetree says. A
//! command goes to all of them, repeated across the word. Commands are by memory write and take
//! the device out of reading as memory, so it's put back after each operation, and interrupts
//! don't touch it meanwhile because nothing else uses it.
//!
//! Writes go through the chips' write buffers where CFI's query says they have them (command 0xe8,
//! the count, the words, then 0xd0), a buffer's worth at a time without crossing one's boundary;
//! otherwise a word at a time. QEMU's model writes its file once a buffer rather than once a word,
//! which is hundreds of times faster for a bootloader's swap.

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
const WRITE_TO_BUFFER: u32 = both_chips(0xe8);
const BLOCK_ERASE: u32 = both_chips(0x20);
const CONFIRM: u32 = both_chips(0xd0);
const READY: u32 = both_chips(0x80);
const ANY_ERROR: u32 = both_chips(0x3a);

const QUERY_INDEX: usize = 0x55 * WORD;
const QUERY_STRING_AT: usize = 0x10 * WORD;
/// log2 of the most bytes a chip takes in a buffered write, or 0 if it can't.
const QUERY_BUFFER_AT: usize = 0x2a * WORD;
/// The most this asks for at once, for the whole bus.
const MOST_BUFFER: usize = 4096;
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
pub struct CfiFlash {
    /// Bytes of the bus in one buffered write, or 0 to write a word at a time.
    buffer: usize,
}

impl CfiFlash {
    /// Checks there's a CFI flash where the devicetree says, and how much its write buffers take.
    pub fn probe() -> Result<Self, StorageError> {
        write_word(QUERY_INDEX, READ_QUERY);
        let found = [0, 1, 2].map(|index| read_word(QUERY_STRING_AT + index * WORD) & 0xff);
        let buffer_log2 = read_word(QUERY_BUFFER_AT) & 0xff;
        write_word(0, READ_ARRAY);
        if found != [u32::from(b'Q'), u32::from(b'R'), u32::from(b'Y')] {
            return Err(StorageError::NoDevice);
        }
        let buffer = match buffer_log2 {
            1..=16 => ((1usize << buffer_log2) * CHIPS).min(MOST_BUFFER),
            _ => 0,
        };
        Ok(Self {
            buffer: if buffer >= 2 * WORD { buffer } else { 0 },
        })
    }

    /// Writes whole words at `offset`, all inside one buffer's span, through the write buffer.
    fn write_buffered(&mut self, offset: usize, words: &[[u8; WORD]]) -> Result<(), StorageError> {
        if let [word] = words {
            // QEMU's model takes a buffered write of one word as a programming error.
            write_word(offset, WORD_PROGRAM);
            write_word(offset, u32::from_le_bytes(*word));
            return self.wait_ready(offset);
        }
        write_word(offset, WRITE_TO_BUFFER);
        if !(0..POLLS).any(|_| read_word(offset) & READY == READY) {
            write_word(offset, READ_ARRAY);
            return Err(StorageError::Timeout);
        }
        write_word(offset, both_chips(words.len() as u32 - 1));
        for (index, word) in words.iter().enumerate() {
            write_word(offset + index * WORD, u32::from_le_bytes(*word));
        }
        write_word(offset, CONFIRM);
        self.wait_ready(offset)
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
        let words = data.as_chunks::<WORD>().0;
        if self.buffer != 0 {
            let mut done = 0;
            while done < words.len() {
                let at = offset + done * WORD;
                // To the end of this buffer's span, or of the data.
                let count = ((self.buffer - at % self.buffer) / WORD).min(words.len() - done);
                self.write_buffered(at, &words[done..done + count])?;
                done += count;
            }
            return Ok(());
        }
        // A word at a time, which all such chips can do.
        for (index, word) in words.iter().enumerate() {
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
