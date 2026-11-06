//! Core dumps in Zephyr's format: what a CPU's registers and chosen memory held when the kernel met an
//! error it couldn't go on from, for a debugger to look at afterwards.
//!
//! The format is Zephyr's own, version 2, byte for byte, so that Zephyr's `coredump_serial_log_parser.py`
//! and `coredump_gdbserver.py` read what this writes, and GDB can open it through them. Everything is
//! little-endian and packed:
//!
//! | Block | Holds |
//! |---|---|
//! | Header | `"ZE"`, version (u16), target code (u16), log2 of pointer bits (u8), flags (u8), reason (u32) |
//! | Architecture | `'A'`, its version (u16), its length (u16), then the registers as the target lays them out |
//! | Memory, any number | `'M'`, version 1 (u16), start and end as pointers, then the bytes in between |
//!
//! On a console, as Zephyr's logging backend has it, a dump is `#CD:BEGIN#`, lines of `#CD:` and hex,
//! and `#CD:END#`. In flash it's a header of this crate's own after the dump, written last, with a
//! CRC-32 of everything, so that a dump cut short by losing power, or by the dump itself going wrong, is
//! never taken for a whole one: see [`stored`].

use crate::storage::{Flash, StorageError};

/// Zephyr's `enum coredump_tgt_code`.
pub mod target {
    pub const UNKNOWN: u16 = 0;
    pub const X86: u16 = 1;
    pub const X86_64: u16 = 2;
    pub const ARM_CORTEX_M: u16 = 3;
    pub const RISC_V: u16 = 4;
    pub const XTENSA: u16 = 5;
    pub const ARM64: u16 = 6;
}

/// Zephyr's `enum k_fatal_error_reason`, which is what a dump's header says it was for.
pub mod reason {
    /// A CPU exception: a fault the hardware raised.
    pub const CPU_EXCEPTION: u32 = 0;
    pub const SPURIOUS_IRQ: u32 = 1;
    pub const STACK_CHK_FAIL: u32 = 2;
    pub const KERNEL_OOPS: u32 = 3;
    /// What a Rust panic is.
    pub const KERNEL_PANIC: u32 = 4;
}

pub const HEADER_VERSION: u16 = 2;
pub const MEMORY_VERSION: u16 = 1;
/// The header, before any block.
pub const HEADER_SIZE: usize = 12;
/// An architecture block's own header.
pub const ARCH_HEADER_SIZE: usize = 5;

/// Where a dump's bytes go, as they're made. Nothing can be allocated at the point a dump is taken,
/// so it's all streamed.
pub trait Sink {
    fn put(&mut self, bytes: &[u8]);
}

/// Lays a dump out, a block at a time, into a sink.
pub struct Writer<S: Sink> {
    sink: S,
    pointer_bytes: usize,
}

impl<S: Sink> Writer<S> {
    /// Starts a dump with its header. `pointer_bytes` is 4 or 8, the target's.
    pub fn begin(mut sink: S, target: u16, pointer_bytes: usize, reason: u32) -> Self {
        assert!(pointer_bytes == 4 || pointer_bytes == 8, "a pointer is 4 or 8 bytes");
        let mut header = [0; HEADER_SIZE];
        header[..2].copy_from_slice(b"ZE");
        header[2..4].copy_from_slice(&HEADER_VERSION.to_le_bytes());
        header[4..6].copy_from_slice(&target.to_le_bytes());
        header[6] = if pointer_bytes == 8 { 6 } else { 5 };
        header[7] = 0;
        header[8..12].copy_from_slice(&reason.to_le_bytes());
        sink.put(&header);
        Self { sink, pointer_bytes }
    }

    /// The registers, as the target's architecture block lays them out.
    pub fn arch(&mut self, version: u16, block: &[u8]) {
        let length = u16::try_from(block.len()).expect("an architecture block is short");
        let mut header = [0; ARCH_HEADER_SIZE];
        header[0] = b'A';
        header[1..3].copy_from_slice(&version.to_le_bytes());
        header[3..5].copy_from_slice(&length.to_le_bytes());
        self.sink.put(&header);
        self.sink.put(block);
    }

    /// A block of memory, from `start`, with what it holds.
    pub fn memory(&mut self, start: u64, bytes: &[u8]) {
        let mut header = [0; 3 + 16];
        header[0] = b'M';
        header[1..3].copy_from_slice(&MEMORY_VERSION.to_le_bytes());
        let end = start + bytes.len() as u64;
        let width = self.pointer_bytes;
        header[3..3 + width].copy_from_slice(&start.to_le_bytes()[..width]);
        header[3 + width..3 + 2 * width].copy_from_slice(&end.to_le_bytes()[..width]);
        self.sink.put(&header[..3 + 2 * width]);
        self.sink.put(bytes);
    }

    /// The header of a block of memory, for a caller that then puts its bytes in itself, a piece at a
    /// time, as one that reads them from somewhere awkward would.
    pub fn memory_header(&mut self, start: u64, length: u64) {
        let mut header = [0; 3 + 16];
        header[0] = b'M';
        header[1..3].copy_from_slice(&MEMORY_VERSION.to_le_bytes());
        let width = self.pointer_bytes;
        header[3..3 + width].copy_from_slice(&start.to_le_bytes()[..width]);
        header[3 + width..3 + 2 * width].copy_from_slice(&(start + length).to_le_bytes()[..width]);
        self.sink.put(&header[..3 + 2 * width]);
    }

    /// More bytes of the block whose header was just put.
    pub fn bytes(&mut self, bytes: &[u8]) {
        self.sink.put(bytes);
    }

    pub fn finish(self) -> S {
        self.sink
    }
}

/// Where the stack pointer is in a target's architecture block, as a word index, and how wide its words
/// are: what's needed to find the stack that was in use.
fn stack_pointer_slot(target: u16, block_length: usize) -> Option<(usize, usize)> {
    match target {
        target::ARM_CORTEX_M => Some((8, 4)),
        // x2, of x0 to x31: the width is in the length.
        target::RISC_V if block_length == 33 * 4 => Some((2, 4)),
        target::RISC_V if block_length == 33 * 8 => Some((2, 8)),
        // Only version 2's block has it, after x0 to x18, the link register, SPSR, ELR and FP.
        target::ARM64 if block_length == 24 * 8 => Some((23, 8)),
        // After the vector, the error code, and rax, rcx, rdx, rsi and rdi.
        target::X86_64 => Some((7, 8)),
        // ia32's, after the vector, the error code, and eax, ecx, edx and ebx.
        target::X86 => Some((6, 4)),
        // a1, after a word of SoC, version and toolchain, then the PC, EXCCAUSE, EXCVADDR, SAR, PS,
        // SCOMPARE1 and a0: the block as the dc233c has it, with SCOMPARE1 and the loop registers.
        target::XTENSA if block_length == 4 + 25 * 4 => Some((8, 4)),
        _ => None,
    }
}

/// The stack pointer an architecture block says the CPU had, if it says.
pub fn stack_pointer(target: u16, block: &[u8]) -> Option<u64> {
    let (slot, width) = stack_pointer_slot(target, block.len())?;
    let bytes = block.get(slot * width..(slot + 1) * width)?;
    let mut word = [0; 8];
    word[..width].copy_from_slice(bytes);
    Some(u64::from_le_bytes(word))
}

/// What of a stack to dump: from the stack pointer up, as stacks grow down, as far as `limit` bytes
/// but no further than the end of the memory it's in. Nothing if it isn't in that memory at all, as
/// a stack pointer that's gone wrong may well not be.
pub fn stack_top(sp: u64, memory: core::ops::Range<u64>, limit: u64) -> Option<core::ops::Range<u64>> {
    if !memory.contains(&sp) {
        return None;
    }
    Some(sp..sp.saturating_add(limit).min(memory.end))
}

/// What Zephyr's logging backend prints first, last, and instead if a dump couldn't be made.
pub const LOG_PREFIX: &str = "#CD:";
pub const LOG_BEGIN: &str = "#CD:BEGIN#";
pub const LOG_END: &str = "#CD:END#";
pub const LOG_ERROR: &str = "#CD:ERROR CANNOT DUMP#";

/// Bytes of a dump on a line of the console.
pub const LOG_LINE_BYTES: usize = 32;

/// A dump on the console, as Zephyr's logging backend prints it: whole lines of hex, each handed to
/// `print` with no newline.
pub struct HexLines<P: FnMut(&str)> {
    print: P,
    line: [u8; LOG_PREFIX.len() + 2 * LOG_LINE_BYTES],
    used: usize,
    /// Everything that's gone by, for a check at the end.
    pub total: usize,
}

impl<P: FnMut(&str)> HexLines<P> {
    pub fn begin(mut print: P) -> Self {
        print(LOG_BEGIN);
        let mut line = [0; LOG_PREFIX.len() + 2 * LOG_LINE_BYTES];
        line[..LOG_PREFIX.len()].copy_from_slice(LOG_PREFIX.as_bytes());
        Self {
            print,
            line,
            used: 0,
            total: 0,
        }
    }

    fn flush_line(&mut self) {
        if self.used > 0 {
            let end = LOG_PREFIX.len() + 2 * self.used;
            // Only hex digits and the prefix are ever in it.
            (self.print)(core::str::from_utf8(&self.line[..end]).unwrap_or(LOG_ERROR));
            self.used = 0;
        }
    }

    /// Ends the dump, or says it's no good.
    pub fn end(mut self, failed: bool) {
        self.flush_line();
        (self.print)(if failed { LOG_ERROR } else { LOG_END });
    }
}

impl<P: FnMut(&str)> Sink for HexLines<P> {
    fn put(&mut self, bytes: &[u8]) {
        const DIGITS: &[u8; 16] = b"0123456789abcdef";
        for byte in bytes {
            let at = LOG_PREFIX.len() + 2 * self.used;
            self.line[at] = DIGITS[usize::from(byte >> 4)];
            self.line[at + 1] = DIGITS[usize::from(byte & 15)];
            self.used += 1;
            if self.used == LOG_LINE_BYTES {
                self.flush_line();
            }
        }
        self.total += bytes.len();
    }
}

/// A dump kept in flash, to be read after the next boot.
///
/// ```text
/// | dump ... | padding to a write unit | header (16 bytes, in a write unit of its own) |
/// ```
///
/// The header goes at the very end of the partition, and is written only once the rest is. Until then
/// it's erased, and nothing is found. It says:
///
/// | Bytes | Holds |
/// |---|---|
/// | 0..2 | `"CD"` |
/// | 2..4 | this layout's version, 1 |
/// | 4..8 | how long the dump is |
/// | 8..12 | CRC-32 of the dump |
/// | 12..16 | CRC-32 of the twelve before |
///
/// Zephyr's flash backend has its header at the start, with a 16-bit sum of the bytes: this keeps the
/// idea and is stricter about it, as losing power while a dump is written is exactly when it's wanted.
pub mod stored {
    use super::*;
    use crate::crc::crc32_ieee_update;

    pub const MAGIC: &[u8; 2] = b"CD";
    pub const VERSION: u16 = 1;
    pub const HEADER_SIZE: usize = 16;
    /// The most a write unit can be here, as one is staged on the stack.
    pub const MAX_WRITE_UNIT: usize = 64;

    /// What was found in a partition.
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub struct Info {
        pub length: usize,
        pub crc: u32,
    }

    fn header_offset(flash: &impl Flash) -> Option<usize> {
        let geometry = flash.geometry();
        let unit = geometry
            .write_size
            .max(HEADER_SIZE)
            .next_multiple_of(geometry.write_size.max(1));
        geometry.size.checked_sub(unit)
    }

    /// How much of a dump a partition can hold.
    pub fn capacity(flash: &impl Flash) -> usize {
        header_offset(flash).unwrap_or(0)
    }

    /// Streams a dump into flash. Whatever goes wrong, nothing's found afterwards unless every byte of
    /// it got there, and [`StoredSink::finish`] wrote the header.
    pub struct StoredSink<F: Flash> {
        flash: F,
        unit: [u8; MAX_WRITE_UNIT],
        staged: usize,
        written: usize,
        crc: u32,
        /// The first thing that went wrong, which ends the dump.
        pub error: Option<StorageError>,
        /// The dump didn't fit.
        pub overflowed: bool,
    }

    impl<F: Flash> StoredSink<F> {
        /// Erases the partition, all of it, which leaves no old dump to be found.
        pub fn new(mut flash: F) -> Self {
            let geometry = flash.geometry();
            let mut error = None;
            if geometry.write_size > MAX_WRITE_UNIT || geometry.size < 2 * HEADER_SIZE.max(geometry.write_size) {
                error = Some(StorageError::Unsupported);
            } else if let Err(failed) = flash.erase(0, geometry.size) {
                error = Some(failed);
            }
            Self {
                flash,
                unit: [0xff; MAX_WRITE_UNIT],
                staged: 0,
                written: 0,
                crc: 0,
                error,
                overflowed: false,
            }
        }

        fn write_unit(&mut self) {
            let size = self.flash.geometry().write_size;
            if self.error.is_none()
                && let Err(failed) = self.flash.write(self.written, &self.unit[..size])
            {
                self.error = Some(failed);
            }
            self.written += size;
            self.staged = 0;
            self.unit = [0xff; MAX_WRITE_UNIT];
        }

        /// Stops without a header, as a dump cut short does, and gives the flash back.
        pub fn abandon(self) -> F {
            self.flash
        }

        /// Writes the header, if everything else got there. Returns what was stored, and the flash.
        pub fn finish(mut self) -> (Result<Info, StorageError>, F) {
            let length = self.written + self.staged;
            if self.staged > 0 {
                self.write_unit();
            }
            if self.overflowed {
                return (Err(StorageError::OutOfRange), self.flash);
            }
            if let Some(error) = self.error {
                return (Err(error), self.flash);
            }
            let mut header = [0; HEADER_SIZE];
            header[..2].copy_from_slice(MAGIC);
            header[2..4].copy_from_slice(&VERSION.to_le_bytes());
            header[4..8].copy_from_slice(&(length as u32).to_le_bytes());
            header[8..12].copy_from_slice(&self.crc.to_le_bytes());
            let check = crc32_ieee_update(0, &header[..12]);
            header[12..16].copy_from_slice(&check.to_le_bytes());
            let at = header_offset(&self.flash).expect("checked when made");
            let size = self.flash.geometry().write_size.max(1);
            let mut unit = [0xff; HEADER_SIZE + MAX_WRITE_UNIT];
            unit[..HEADER_SIZE].copy_from_slice(&header);
            let span = HEADER_SIZE.next_multiple_of(size);
            let result = self
                .flash
                .write(at, &unit[..span])
                .map(|()| Info { length, crc: self.crc });
            (result, self.flash)
        }
    }

    impl<F: Flash> Sink for StoredSink<F> {
        fn put(&mut self, bytes: &[u8]) {
            let size = self.flash.geometry().write_size.max(1);
            let room = capacity(&self.flash);
            for byte in bytes {
                if self.written + self.staged >= room {
                    self.overflowed = true;
                    return;
                }
                self.crc = crc32_ieee_update(self.crc, core::slice::from_ref(byte));
                self.unit[self.staged] = *byte;
                self.staged += 1;
                if self.staged == size {
                    self.write_unit();
                }
            }
        }
    }

    /// The header a partition has, if it's a good one. Says nothing about the dump itself: [`verify`]
    /// does that.
    pub fn find(flash: &mut impl Flash) -> Result<Option<Info>, StorageError> {
        let Some(at) = header_offset(flash) else {
            return Ok(None);
        };
        let mut header = [0; HEADER_SIZE];
        flash.read(at, &mut header)?;
        let word = |at: usize| u32::from_le_bytes([header[at], header[at + 1], header[at + 2], header[at + 3]]);
        if &header[..2] != MAGIC
            || u16::from_le_bytes([header[2], header[3]]) != VERSION
            || crc32_ieee_update(0, &header[..12]) != word(12)
        {
            return Ok(None);
        }
        let length = word(4) as usize;
        if length > at {
            return Ok(None);
        }
        Ok(Some(Info { length, crc: word(8) }))
    }

    /// Reads a stored dump, a piece at a time, to `each`, and checks it all against its CRC. Only once
    /// that's done is what went by known to be the dump.
    pub fn read_all(flash: &mut impl Flash, info: Info, mut each: impl FnMut(&[u8])) -> Result<bool, StorageError> {
        let mut crc = 0;
        let mut piece = [0; 64];
        let mut at = 0;
        while at < info.length {
            let length = piece.len().min(info.length - at);
            flash.read(at, &mut piece[..length])?;
            crc = crc32_ieee_update(crc, &piece[..length]);
            each(&piece[..length]);
            at += length;
        }
        Ok(crc == info.crc)
    }

    /// Whether a dump is stored, and whole.
    pub fn verify(flash: &mut impl Flash) -> Result<Option<Info>, StorageError> {
        match find(flash)? {
            Some(info) if read_all(flash, info, |_| {})? => Ok(Some(info)),
            _ => Ok(None),
        }
    }

    /// Copies out of a stored dump, from `offset`, and returns how much there was.
    pub fn copy(flash: &mut impl Flash, info: Info, offset: usize, out: &mut [u8]) -> Result<usize, StorageError> {
        if offset >= info.length {
            return Ok(0);
        }
        let length = out.len().min(info.length - offset);
        flash.read(offset, &mut out[..length])?;
        Ok(length)
    }

    /// Makes a stored dump unfindable without erasing it: the header's programmed to zeroes, which
    /// flash can always do. Zephyr's `COREDUMP_CMD_INVALIDATE_STORED_DUMP`.
    pub fn invalidate(flash: &mut impl Flash) -> Result<(), StorageError> {
        let Some(at) = header_offset(flash) else {
            return Ok(());
        };
        let size = flash.geometry().write_size.max(1);
        let zeroes = [0; HEADER_SIZE + MAX_WRITE_UNIT];
        flash.write(at, &zeroes[..HEADER_SIZE.next_multiple_of(size)])
    }

    /// Erases the whole partition. Zephyr's `COREDUMP_CMD_ERASE_STORED_DUMP`.
    pub fn erase(flash: &mut impl Flash) -> Result<(), StorageError> {
        let size = flash.geometry().size;
        flash.erase(0, size)
    }
}

/// A dump read back, for tests here and for whatever wants to look inside one.
pub mod parse {
    /// One block of a dump.
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub enum Block<'a> {
        Arch { version: u16, registers: &'a [u8] },
        Memory { start: u64, bytes: &'a [u8] },
    }

    /// The header of a dump.
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub struct Header {
        pub version: u16,
        pub target: u16,
        pub pointer_bytes: usize,
        pub reason: u32,
    }

    /// Splits a dump into its header and blocks, or `None` if it isn't one. Anything that doesn't add up
    /// is refused, as a dump comes from a machine that had just gone wrong.
    pub fn parse<'a>(dump: &'a [u8], blocks: &mut [Option<Block<'a>>]) -> Option<(Header, usize)> {
        let header = dump.get(..super::HEADER_SIZE)?;
        if &header[..2] != b"ZE" {
            return None;
        }
        let version = u16::from_le_bytes([header[2], header[3]]);
        let pointer_bytes = match header[6] {
            5 => 4,
            6 => 8,
            _ => return None,
        };
        let parsed = Header {
            version,
            target: u16::from_le_bytes([header[4], header[5]]),
            pointer_bytes,
            reason: u32::from_le_bytes([header[8], header[9], header[10], header[11]]),
        };
        let mut at = super::HEADER_SIZE;
        let mut count = 0;
        let pointer = |bytes: &[u8]| {
            let mut word = [0; 8];
            word[..bytes.len()].copy_from_slice(bytes);
            u64::from_le_bytes(word)
        };
        while at < dump.len() {
            let block = match dump[at] {
                b'A' => {
                    let head = dump.get(at..at + super::ARCH_HEADER_SIZE)?;
                    let version = u16::from_le_bytes([head[1], head[2]]);
                    let length = usize::from(u16::from_le_bytes([head[3], head[4]]));
                    at += super::ARCH_HEADER_SIZE;
                    let registers = dump.get(at..at + length)?;
                    at += length;
                    Block::Arch { version, registers }
                }
                b'M' => {
                    let head = dump.get(at..at + 3 + 2 * pointer_bytes)?;
                    if u16::from_le_bytes([head[1], head[2]]) != super::MEMORY_VERSION {
                        return None;
                    }
                    let start = pointer(&head[3..3 + pointer_bytes]);
                    let end = pointer(&head[3 + pointer_bytes..]);
                    let length = usize::try_from(end.checked_sub(start)?).ok()?;
                    at += head.len();
                    let bytes = dump.get(at..at.checked_add(length)?)?;
                    at += length;
                    Block::Memory { start, bytes }
                }
                _ => return None,
            };
            *blocks.get_mut(count)? = Some(block);
            count += 1;
        }
        Some((parsed, count))
    }
}

#[cfg(test)]
mod tests {
    use super::parse::{Block, parse};
    use super::*;
    use crate::storage::sim::SimFlash;
    use std::string::String;
    use std::vec;
    use std::vec::Vec;

    struct Collect(Vec<u8>);

    impl Sink for Collect {
        fn put(&mut self, bytes: &[u8]) {
            self.0.extend_from_slice(bytes);
        }
    }

    fn sample<S: Sink>(sink: S, pointer_bytes: usize) -> S {
        let mut writer = Writer::begin(sink, target::RISC_V, pointer_bytes, reason::CPU_EXCEPTION);
        writer.arch(4, &[0x11; 33 * 8]);
        writer.memory(0x8000_1000, b"stack contents here");
        writer.memory_header(0x8000_2000, 3);
        writer.bytes(b"ab");
        writer.bytes(b"c");
        writer.finish()
    }

    #[test]
    fn the_header_is_zephyrs_byte_for_byte() {
        let dump = Writer::begin(Collect(Vec::new()), target::ARM_CORTEX_M, 4, reason::KERNEL_PANIC)
            .finish()
            .0;
        // As Zephyr's `struct coredump_hdr_t`, packed, for a 32-bit Cortex-M after k_panic().
        assert_eq!(dump, [b'Z', b'E', 2, 0, 3, 0, 5, 0, 4, 0, 0, 0]);
    }

    #[test]
    fn blocks_are_zephyrs_byte_for_byte() {
        let mut writer = Writer::begin(Collect(Vec::new()), target::ARM64, 8, 0);
        writer.arch(2, &[0xaa, 0xbb]);
        writer.memory(0x4000_0010, &[1, 2, 3]);
        let dump = writer.finish().0;
        let blocks = &dump[HEADER_SIZE..];
        assert_eq!(&blocks[..7], &[b'A', 2, 0, 2, 0, 0xaa, 0xbb]);
        let memory = &blocks[7..];
        assert_eq!(memory[0], b'M');
        assert_eq!(&memory[1..3], &[1, 0]);
        assert_eq!(&memory[3..11], &0x4000_0010u64.to_le_bytes());
        assert_eq!(&memory[11..19], &0x4000_0013u64.to_le_bytes());
        assert_eq!(&memory[19..], &[1, 2, 3]);
    }

    #[test]
    fn what_is_written_parses_back() {
        for width in [4, 8] {
            let dump = sample(Collect(Vec::new()), width).0;
            let mut blocks = [None; 4];
            let (header, count) = parse(&dump, &mut blocks).unwrap();
            assert_eq!(header.pointer_bytes, width);
            assert_eq!(header.target, target::RISC_V);
            assert_eq!(count, 3);
            assert_eq!(
                blocks[0],
                Some(Block::Arch {
                    version: 4,
                    registers: &[0x11; 33 * 8]
                })
            );
            assert_eq!(
                blocks[1],
                Some(Block::Memory {
                    start: 0x8000_1000,
                    bytes: b"stack contents here"
                })
            );
            assert_eq!(
                blocks[2],
                Some(Block::Memory {
                    start: 0x8000_2000,
                    bytes: b"abc"
                })
            );
            // Cut anywhere but between blocks, it's refused rather than read past.
            let arch_end = HEADER_SIZE + ARCH_HEADER_SIZE + 33 * 8;
            let first_end = arch_end + 3 + 2 * width + 19;
            for end in HEADER_SIZE + 1..dump.len() {
                let between = end == arch_end || end == first_end;
                assert_eq!(parse(&dump[..end], &mut [None; 4]).is_some(), between, "cut at {end}");
            }
        }
    }

    impl Sink for &mut Collect {
        fn put(&mut self, bytes: &[u8]) {
            self.0.extend_from_slice(bytes);
        }
    }

    #[test]
    fn on_the_console_it_is_zephyrs_hex_lines() {
        let mut lines: Vec<String> = Vec::new();
        let mut raw = Collect(Vec::new());
        let sink = HexLines::begin(|line: &str| lines.push(line.into()));
        let mut both = Tee(sink, &mut raw);
        let mut writer = Writer::begin(&mut both, target::X86_64, 8, 0);
        writer.memory(0x1000, &[0xab; 70]);
        drop(writer);
        let Tee(sink, _) = both;
        let total = sink.total;
        sink.end(false);
        assert_eq!(lines.first().map(String::as_str), Some(LOG_BEGIN));
        assert_eq!(lines.last().map(String::as_str), Some(LOG_END));
        let mut decoded = Vec::new();
        for line in &lines[1..lines.len() - 1] {
            let hex = line.strip_prefix(LOG_PREFIX).unwrap();
            assert!(hex.len() <= 2 * LOG_LINE_BYTES && hex.len() % 2 == 0);
            assert!(
                hex.bytes()
                    .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
            );
            for pair in hex.as_bytes().chunks(2) {
                decoded.push(u8::from_str_radix(core::str::from_utf8(pair).unwrap(), 16).unwrap());
            }
        }
        assert_eq!(decoded, raw.0);
        assert_eq!(total, raw.0.len());
    }

    struct Tee<A: Sink, B: Sink>(A, B);

    impl<A: Sink, B: Sink> Sink for Tee<A, B> {
        fn put(&mut self, bytes: &[u8]) {
            self.0.put(bytes);
            self.1.put(bytes);
        }
    }

    impl<A: Sink, B: Sink> Sink for &mut Tee<A, B> {
        fn put(&mut self, bytes: &[u8]) {
            self.0.put(bytes);
            self.1.put(bytes);
        }
    }

    #[test]
    fn the_stack_pointer_is_where_each_target_has_it() {
        let mut block = vec![0; 33 * 8];
        block[16..24].copy_from_slice(&0x8000_1230u64.to_le_bytes());
        assert_eq!(stack_pointer(target::RISC_V, &block), Some(0x8000_1230));
        let mut block = vec![0; 33 * 4];
        block[8..12].copy_from_slice(&0x8000_1230u32.to_le_bytes());
        assert_eq!(stack_pointer(target::RISC_V, &block), Some(0x8000_1230));
        let mut block = vec![0; 24 * 8];
        block[23 * 8..].copy_from_slice(&0x4000_8000u64.to_le_bytes());
        assert_eq!(stack_pointer(target::ARM64, &block), Some(0x4000_8000));
        // Version 1 has no stack pointer.
        assert_eq!(stack_pointer(target::ARM64, &block[..22 * 8]), None);
        let mut block = vec![0; 17 * 4];
        block[32..36].copy_from_slice(&0x2000_0ff0u32.to_le_bytes());
        assert_eq!(stack_pointer(target::ARM_CORTEX_M, &block), Some(0x2000_0ff0));
        let mut block = vec![0; 22 * 8];
        block[56..64].copy_from_slice(&0x0010_0000u64.to_le_bytes());
        assert_eq!(stack_pointer(target::X86_64, &block), Some(0x0010_0000));
        assert_eq!(stack_pointer(target::XTENSA, &block), None);
        let mut block = vec![0; 13 * 4];
        block[24..28].copy_from_slice(&0x0020_0000u32.to_le_bytes());
        assert_eq!(stack_pointer(target::X86, &block), Some(0x0020_0000));
        let mut block = vec![0; 4 + 25 * 4];
        block[32..36].copy_from_slice(&0x0010_8000u32.to_le_bytes());
        assert_eq!(stack_pointer(target::XTENSA, &block), Some(0x0010_8000));
    }

    #[test]
    fn a_stack_is_dumped_as_far_as_its_memory_goes() {
        assert_eq!(stack_top(0x1000, 0x800..0x2000, 0x100), Some(0x1000..0x1100));
        assert_eq!(stack_top(0x1f80, 0x800..0x2000, 0x100), Some(0x1f80..0x2000));
        assert_eq!(stack_top(0x2000, 0x800..0x2000, 0x100), None);
        assert_eq!(stack_top(0x10, 0x800..0x2000, 0x100), None);
        assert_eq!(
            stack_top(u64::MAX - 1, 0..u64::MAX, 0x100),
            Some(u64::MAX - 1..u64::MAX)
        );
    }

    #[test]
    fn a_failed_dump_says_so_on_the_console() {
        let mut lines: Vec<String> = Vec::new();
        HexLines::begin(|line: &str| lines.push(line.into())).end(true);
        assert_eq!(lines, [LOG_BEGIN, LOG_ERROR]);
    }

    fn stored_dump(flash: SimFlash<Vec<u8>>) -> (Vec<u8>, Result<stored::Info, StorageError>, SimFlash<Vec<u8>>) {
        let mut expected = Collect(Vec::new());
        sample(&mut expected, 4);
        let (result, flash) = sample(stored::StoredSink::new(flash), 4).finish();
        (expected.0, result, flash)
    }

    #[test]
    fn a_stored_dump_comes_back_whole() {
        for write_size in [1, 4, 8, 16, 32] {
            let flash = SimFlash::new(vec![0; 2 * 4096], 4096, write_size);
            let (expected, result, mut flash) = stored_dump(flash);
            let info = result.unwrap();
            assert_eq!(info.length, expected.len());
            assert_eq!(stored::verify(&mut flash).unwrap(), Some(info));
            let mut back = vec![0; expected.len() + 10];
            assert_eq!(stored::copy(&mut flash, info, 0, &mut back).unwrap(), expected.len());
            assert_eq!(&back[..expected.len()], &expected[..]);
            assert_eq!(stored::copy(&mut flash, info, 5, &mut back[..3]).unwrap(), 3);
            assert_eq!(&back[..3], &expected[5..8]);
            stored::invalidate(&mut flash).unwrap();
            assert_eq!(stored::find(&mut flash).unwrap(), None);
        }
    }

    #[test]
    fn an_old_dump_is_gone_once_a_new_one_starts() {
        let flash = SimFlash::new(vec![0; 4096], 4096, 4);
        let (_, result, flash) = stored_dump(flash);
        result.unwrap();
        // The next fault erases first, and if it then goes no further, nothing is found.
        let mut flash = stored::StoredSink::new(flash).abandon();
        assert_eq!(stored::find(&mut flash).unwrap(), None);
    }

    #[test]
    fn a_dump_too_big_for_its_partition_is_never_found() {
        let flash = SimFlash::new(vec![0; 64], 64, 4);
        let mut sink = stored::StoredSink::new(flash);
        sink.put(&[7; 100]);
        assert!(sink.overflowed);
        let (result, mut flash) = sink.finish();
        assert_eq!(result, Err(StorageError::OutOfRange));
        assert_eq!(stored::find(&mut flash).unwrap(), None);
    }

    /// Flash that refuses one write, and takes everything else.
    struct Refusing {
        flash: SimFlash<Vec<u8>>,
        refuse: usize,
    }

    impl Flash for Refusing {
        fn geometry(&self) -> crate::storage::FlashGeometry {
            self.flash.geometry()
        }
        fn read(&mut self, offset: usize, buffer: &mut [u8]) -> Result<(), StorageError> {
            self.flash.read(offset, buffer)
        }
        fn write(&mut self, offset: usize, data: &[u8]) -> Result<(), StorageError> {
            self.refuse = self.refuse.wrapping_sub(1);
            if self.refuse == 0 {
                return Err(StorageError::Device);
            }
            self.flash.write(offset, data)
        }
        fn erase(&mut self, offset: usize, length: usize) -> Result<(), StorageError> {
            self.flash.erase(offset, length)
        }
    }

    #[test]
    fn a_write_that_failed_leaves_no_header() {
        // A flash error that isn't the power going: what comes after works, the header included, and
        // still it mustn't be written, as the dump isn't whole.
        for refuse in 1..20 {
            let flash = Refusing {
                flash: SimFlash::new(vec![0; 4096], 4096, 4),
                refuse,
            };
            let (result, mut flash) = sample(stored::StoredSink::new(flash), 8).finish();
            assert_eq!(result, Err(StorageError::Device), "write {refuse}");
            assert_eq!(stored::find(&mut flash).unwrap(), None, "write {refuse}");
        }
    }

    #[test]
    fn damage_anywhere_in_a_stored_dump_is_found() {
        let flash = SimFlash::new(vec![0; 4096], 4096, 4);
        let (expected, result, flash) = stored_dump(flash);
        let info = result.unwrap();
        let memory = flash_memory(flash);
        for at in (0..expected.len()).chain(4096 - stored::HEADER_SIZE..4096) {
            for bit in [0, 3, 7] {
                let mut damaged = memory.clone();
                damaged[at] ^= 1 << bit;
                // Programming only clears bits, so the damage goes in through flash that takes anything.
                let mut copy = SimFlashRaw(damaged);
                let found = stored::verify(&mut copy).unwrap();
                assert_ne!(found, Some(info), "a flipped bit at {at} went unnoticed");
            }
        }
    }

    fn flash_memory(mut flash: SimFlash<Vec<u8>>) -> Vec<u8> {
        let mut all = vec![0; flash.geometry().size];
        flash.read(0, &mut all).unwrap();
        all
    }

    /// Flash whose bytes are whatever they're given, for damage no program could cause.
    struct SimFlashRaw(Vec<u8>);

    impl Flash for SimFlashRaw {
        fn geometry(&self) -> crate::storage::FlashGeometry {
            crate::storage::FlashGeometry {
                size: self.0.len(),
                erase_size: self.0.len(),
                write_size: 4,
            }
        }
        fn read(&mut self, offset: usize, buffer: &mut [u8]) -> Result<(), StorageError> {
            buffer.copy_from_slice(&self.0[offset..offset + buffer.len()]);
            Ok(())
        }
        fn write(&mut self, _: usize, _: &[u8]) -> Result<(), StorageError> {
            Err(StorageError::ReadOnly)
        }
        fn erase(&mut self, _: usize, _: usize) -> Result<(), StorageError> {
            Err(StorageError::ReadOnly)
        }
    }

    /// Losing power at any write or erase of storing a dump leaves either no dump or the whole one.
    #[test]
    fn losing_power_while_storing_never_leaves_half_a_dump() {
        let mut expected = Collect(Vec::new());
        sample(&mut expected, 8);
        let mut cuts = 0;
        for budget in 0.. {
            let flash = Cutting {
                memory: vec![0; 2048],
                budget,
                cut: false,
            };
            let (result, mut flash) = sample(stored::StoredSink::new(flash), 8).finish();
            let reached = !flash.cut;
            flash.budget = usize::MAX;
            flash.cut = false;
            match stored::verify(&mut flash).unwrap() {
                Some(info) => {
                    let mut back = vec![0; info.length];
                    stored::copy(&mut flash, info, 0, &mut back).unwrap();
                    assert_eq!(back, expected.0);
                    assert!(result.is_ok());
                }
                None => assert!(result.is_err(), "a dump reported stored at budget {budget} isn't there"),
            }
            if reached {
                break;
            }
            cuts += 1;
        }
        assert!(cuts > 10, "only {cuts} operations to cut");
    }

    /// Flash that stops after so many operations, leaving the one it stops in half done.
    struct Cutting {
        memory: Vec<u8>,
        budget: usize,
        cut: bool,
    }

    impl Cutting {
        fn spend(&mut self) -> bool {
            if self.cut {
                return false;
            }
            if self.budget == 0 {
                self.cut = true;
                return false;
            }
            self.budget -= 1;
            true
        }
    }

    impl Flash for Cutting {
        fn geometry(&self) -> crate::storage::FlashGeometry {
            crate::storage::FlashGeometry {
                size: self.memory.len(),
                erase_size: 1024,
                write_size: 8,
            }
        }
        fn read(&mut self, offset: usize, buffer: &mut [u8]) -> Result<(), StorageError> {
            buffer.copy_from_slice(&self.memory[offset..offset + buffer.len()]);
            Ok(())
        }
        fn write(&mut self, offset: usize, data: &[u8]) -> Result<(), StorageError> {
            let whole = self.spend();
            let length = if whole {
                data.len()
            } else if self.cut {
                data.len() / 2
            } else {
                0
            };
            for (byte, new) in self.memory[offset..offset + length].iter_mut().zip(data) {
                *byte &= new;
            }
            if whole { Ok(()) } else { Err(StorageError::Device) }
        }
        fn erase(&mut self, offset: usize, length: usize) -> Result<(), StorageError> {
            let whole = self.spend();
            let done = if whole {
                length
            } else if self.cut {
                length / 2
            } else {
                0
            };
            self.memory[offset..offset + done].fill(0xff);
            if whole { Ok(()) } else { Err(StorageError::Device) }
        }
    }
}
