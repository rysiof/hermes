//! Zephyr's packet buffer, `pbuf`, which ICMsg is made of: one writer, one reader, packets of up to 64 KiB less
//! one byte in a ring in memory both can see, laid out as Zephyr's is, so that the other end could be Zephyr's.
//!
//! The region holds the reader's index, then, if there's a handshake, a word for it, then, a data cache line on
//! from the start, the writer's index, then the data. Each packet is a 32-bit word with its length in its first two
//! bytes, big-endian, and nothing in the other two, then its bytes, padded to a word. One word's left unused, so a
//! full ring isn't an empty one. Each side keeps its own index to itself and only publishes it; what it reads of
//! the other's is checked before it's used, as the other machine can write anything there.
//!
//! The memory is only ever touched a whole aligned word at a time, through [`Regs`]: on Arm the shared memory of
//! ivshmem is mapped as a device, which takes nothing else.

use crate::regs::Regs;
use core::sync::atomic::{Ordering, fence};

/// The length's word at the start of each packet.
pub const PACKET_LEN_SIZE: usize = 4;
/// An index, and what's left empty between the writer and the reader.
const IDX_SIZE: usize = 4;
/// The smallest data area: a length, a byte, and the unused word, in words.
const MIN_DATA_LEN: usize = (PACKET_LEN_SIZE + 1 + IDX_SIZE).div_ceil(IDX_SIZE) * IDX_SIZE;
/// The longest packet: its length is 16 bits.
pub const MAX_PACKET: usize = 0xffff;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PbufError {
    /// A layout that can't be, or an index from the other end that can't be.
    Invalid,
    /// No room for it, or no room to read it into.
    NoMem,
    /// The writer's index says more than there is.
    Again,
}

impl PbufError {
    pub const fn errno(self) -> i32 {
        match self {
            Self::Invalid => -22,
            Self::NoMem => -12,
            Self::Again => -11,
        }
    }
}

/// Where a buffer's parts are, as offsets into the shared memory: Zephyr's `PBUF_CFG_INIT`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Config {
    pub rd_idx: usize,
    pub handshake: Option<usize>,
    pub wr_idx: usize,
    pub data: usize,
    /// How many bytes of data.
    pub len: usize,
}

impl Config {
    /// A buffer of `size` bytes at `at`, with cache lines of `dcache_alignment` (0 for none), and a handshake word
    /// if `handshake`.
    pub const fn new(at: usize, size: usize, dcache_alignment: usize, handshake: bool) -> Result<Self, PbufError> {
        let words = if handshake { 2 } else { 1 };
        let header = if dcache_alignment > words * IDX_SIZE {
            dcache_alignment
        } else {
            words * IDX_SIZE
        };
        let align = if dcache_alignment > IDX_SIZE {
            dcache_alignment
        } else {
            IDX_SIZE
        };
        if !at.is_multiple_of(align) || !size.is_multiple_of(IDX_SIZE) || size < header + IDX_SIZE + MIN_DATA_LEN {
            return Err(PbufError::Invalid);
        }
        Ok(Self {
            rd_idx: at,
            handshake: if handshake { Some(at + IDX_SIZE) } else { None },
            wr_idx: at + header,
            data: at + header + IDX_SIZE,
            len: size - header - IDX_SIZE,
        })
    }
}

/// How much of the ring is in use between the two indexes.
fn occupied(len: usize, wr: usize, rd: usize) -> usize {
    if rd > wr { len - (rd - wr) } else { wr - rd }
}

fn wrap(len: usize, idx: usize) -> usize {
    if idx >= len { idx % len } else { idx }
}

/// One end of a buffer: its layout, and the index it keeps to itself.
#[derive(Clone, Copy, Debug)]
pub struct Pbuf {
    pub config: Config,
    wr_idx: usize,
    rd_idx: usize,
}

impl Pbuf {
    pub const fn new(config: Config) -> Self {
        Self {
            config,
            wr_idx: 0,
            rd_idx: 0,
        }
    }

    /// Starts the writer's end: both indexes back to 0, in memory too.
    pub fn tx_init(&mut self, mem: &mut impl Regs) {
        self.wr_idx = 0;
        self.rd_idx = 0;
        mem.write(self.config.wr_idx, 0);
        mem.write(self.config.rd_idx, 0);
        fence(Ordering::SeqCst);
    }

    /// Starts the reader's end, which leaves the memory alone.
    pub fn rx_init(&mut self) {
        self.wr_idx = 0;
        self.rd_idx = 0;
    }

    /// The data area's bytes from `idx`, round the ring, into `out`.
    fn copy_out(&self, mem: &mut impl Regs, mut idx: usize, out: &mut [u8]) {
        let mut done = 0;
        while done < out.len() {
            let word = mem.read(self.config.data + idx).to_ne_bytes();
            let take = (out.len() - done).min(IDX_SIZE);
            out[done..done + take].copy_from_slice(&word[..take]);
            done += take;
            idx = wrap(self.config.len, idx + IDX_SIZE);
        }
    }

    /// `bytes` into the data area from `idx`, round the ring, the last word padded with zeros.
    fn copy_in(&self, mem: &mut impl Regs, mut idx: usize, bytes: &[u8]) {
        for chunk in bytes.chunks(IDX_SIZE) {
            let mut word = [0u8; IDX_SIZE];
            word[..chunk.len()].copy_from_slice(chunk);
            mem.write(self.config.data + idx, u32::from_ne_bytes(word));
            idx = wrap(self.config.len, idx + IDX_SIZE);
        }
    }

    /// Writes a packet: all of it, or nothing.
    pub fn write(&mut self, mem: &mut impl Regs, data: &[u8]) -> Result<usize, PbufError> {
        if data.is_empty() || data.len() > MAX_PACKET {
            return Err(PbufError::Invalid);
        }
        fence(Ordering::SeqCst);
        let len = self.config.len;
        let rd = mem.read(self.config.rd_idx) as usize;
        // The reader's index is the other machine's to write: one that can't be is not believed.
        if !rd.is_multiple_of(IDX_SIZE) || rd >= len {
            return Err(PbufError::Invalid);
        }
        let wr = self.wr_idx;
        let free = len - occupied(len, wr, rd) - IDX_SIZE;
        if free < data.len() + PACKET_LEN_SIZE {
            return Err(PbufError::NoMem);
        }
        let header = (data.len() as u16).to_be_bytes();
        mem.write(self.config.data + wr, u32::from_ne_bytes([header[0], header[1], 0, 0]));
        let start = wrap(len, wr + PACKET_LEN_SIZE);
        self.copy_in(mem, start, data);
        let end = wrap(len, (start + data.len()).div_ceil(IDX_SIZE) * IDX_SIZE);
        // The packet's all there before the index says so.
        fence(Ordering::SeqCst);
        self.wr_idx = end;
        mem.write(self.config.wr_idx, end as u32);
        fence(Ordering::SeqCst);
        Ok(data.len())
    }

    /// The writer's index, checked.
    fn writer(&self, mem: &mut impl Regs) -> Result<usize, PbufError> {
        fence(Ordering::SeqCst);
        let wr = mem.read(self.config.wr_idx) as usize;
        if !wr.is_multiple_of(IDX_SIZE) || wr >= self.config.len {
            return Err(PbufError::Invalid);
        }
        Ok(wr)
    }

    /// The length of the next packet, or 0 if there's none.
    pub fn next_len(&self, mem: &mut impl Regs) -> Result<usize, PbufError> {
        let wr = self.writer(mem)?;
        if wr == self.rd_idx {
            return Ok(0);
        }
        let header = mem.read(self.config.data + self.rd_idx).to_ne_bytes();
        Ok(usize::from(u16::from_be_bytes([header[0], header[1]])))
    }

    /// Reads the next packet into `out`: its length, or 0 if there's none.
    pub fn read(&mut self, mem: &mut impl Regs, out: &mut [u8]) -> Result<usize, PbufError> {
        let wr = self.writer(mem)?;
        let len = self.config.len;
        let rd = self.rd_idx;
        if wr == rd {
            return Ok(0);
        }
        let header = mem.read(self.config.data + rd).to_ne_bytes();
        let plen = usize::from(u16::from_be_bytes([header[0], header[1]]));
        if plen > out.len() {
            return Err(PbufError::NoMem);
        }
        if occupied(len, wr, rd) < plen + PACKET_LEN_SIZE {
            return Err(PbufError::Again);
        }
        let start = wrap(len, rd + PACKET_LEN_SIZE);
        self.copy_out(mem, start, &mut out[..plen]);
        let end = wrap(len, (start + plen).div_ceil(IDX_SIZE) * IDX_SIZE);
        fence(Ordering::SeqCst);
        self.rd_idx = end;
        mem.write(self.config.rd_idx, end as u32);
        fence(Ordering::SeqCst);
        Ok(plen)
    }

    /// The first packet the writer wrote, without taking it, if it looks like one: Zephyr's
    /// `pbuf_get_initial_buf`, for an ICMsg that has to see how the other end started.
    pub fn initial(&self, mem: &mut impl Regs, out: &mut [u8]) -> Result<usize, PbufError> {
        if self.rd_idx != 0 {
            return Err(PbufError::Invalid);
        }
        fence(Ordering::SeqCst);
        let wr = mem.read(self.config.wr_idx) as usize;
        if wr == 0 || wr >= self.config.len || wr > 0xffff {
            return Err(PbufError::Invalid);
        }
        let header = mem.read(self.config.data).to_ne_bytes();
        let plen = usize::from(u16::from_be_bytes([header[0], header[1]]));
        if plen + PACKET_LEN_SIZE > wr || plen > out.len() {
            return Err(PbufError::Invalid);
        }
        self.copy_out(mem, PACKET_LEN_SIZE, &mut out[..plen]);
        Ok(plen)
    }

    pub fn handshake_read(&self, mem: &mut impl Regs) -> u32 {
        fence(Ordering::SeqCst);
        self.config.handshake.map_or(0, |at| mem.read(at))
    }

    pub fn handshake_write(&self, mem: &mut impl Regs, value: u32) {
        if let Some(at) = self.config.handshake {
            mem.write(at, value);
            fence(Ordering::SeqCst);
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::vec;
    use std::vec::Vec;

    /// Memory both ends see: a word at a time, as the device's.
    pub(crate) struct Shared(pub Vec<u32>);

    impl Regs for Shared {
        fn read(&mut self, offset: usize) -> u32 {
            assert_eq!(offset % 4, 0, "only aligned words");
            self.0[offset / 4]
        }
        fn write(&mut self, offset: usize, value: u32) {
            assert_eq!(offset % 4, 0, "only aligned words");
            self.0[offset / 4] = value;
        }
    }

    fn pair(size: usize, handshake: bool) -> (Shared, Pbuf, Pbuf) {
        let config = Config::new(0, size, 0, handshake).unwrap();
        let mut mem = Shared(vec![0xa5a5_a5a5; size / 4]);
        let mut tx = Pbuf::new(config);
        let mut rx = Pbuf::new(config);
        tx.tx_init(&mut mem);
        rx.rx_init();
        (mem, tx, rx)
    }

    #[test]
    fn the_layout_is_zephyrs() {
        let plain = Config::new(0x100, 64, 0, false).unwrap();
        assert_eq!(
            (plain.rd_idx, plain.handshake, plain.wr_idx, plain.data, plain.len),
            (0x100, None, 0x104, 0x108, 56)
        );
        let shake = Config::new(0x100, 64, 0, true).unwrap();
        assert_eq!(
            (shake.handshake, shake.wr_idx, shake.data, shake.len),
            (Some(0x104), 0x108, 0x10c, 52)
        );
        let cached = Config::new(0x100, 256, 32, true).unwrap();
        assert_eq!((cached.wr_idx, cached.data, cached.len), (0x120, 0x124, 220));
        assert_eq!(Config::new(0x102, 64, 0, false), Err(PbufError::Invalid));
        assert_eq!(Config::new(0x100, 62, 0, false), Err(PbufError::Invalid));
        assert_eq!(Config::new(0x100, 16, 0, false), Err(PbufError::Invalid));
    }

    #[test]
    fn a_packet_is_its_length_big_endian_then_its_bytes() {
        let (mut mem, mut tx, mut rx) = pair(64, false);
        assert_eq!(tx.write(&mut mem, b"hello"), Ok(5));
        assert_eq!(mem.0[2].to_ne_bytes(), [0, 5, 0, 0]);
        assert_eq!(&mem.0[3].to_ne_bytes(), b"hell");
        assert_eq!(mem.0[1], 12, "the writer's index, past the padding");
        assert_eq!(rx.next_len(&mut mem), Ok(5));
        let mut out = [0u8; 16];
        assert_eq!(rx.read(&mut mem, &mut out), Ok(5));
        assert_eq!(&out[..5], b"hello");
        assert_eq!(mem.0[0], 12, "the reader's index, published");
        assert_eq!(rx.read(&mut mem, &mut out), Ok(0));
    }

    #[test]
    fn packets_go_round_the_ring() {
        let (mut mem, mut tx, mut rx) = pair(64, true);
        let mut out = [0u8; 64];
        for round in 0..50u8 {
            let packet: Vec<u8> = (0..(round % 13 + 1)).map(|i| round ^ i).collect();
            assert_eq!(tx.write(&mut mem, &packet), Ok(packet.len()), "round {round}");
            assert_eq!(rx.read(&mut mem, &mut out), Ok(packet.len()));
            assert_eq!(&out[..packet.len()], &packet[..]);
        }
    }

    #[test]
    fn a_full_ring_refuses_whats_more_and_keeps_a_word_free() {
        let (mut mem, mut tx, mut rx) = pair(64, false);
        // 56 bytes of data: 4 left free, so 52 for packets: 48 bytes and its length, then nothing.
        assert_eq!(tx.write(&mut mem, &[1; 49]), Err(PbufError::NoMem));
        assert_eq!(tx.write(&mut mem, &[1; 48]), Ok(48));
        assert_eq!(tx.write(&mut mem, &[2; 1]), Err(PbufError::NoMem));
        let mut out = [0u8; 64];
        assert_eq!(rx.read(&mut mem, &mut out), Ok(48));
        assert_eq!(tx.write(&mut mem, &[2; 1]), Ok(1));
    }

    #[test]
    fn a_reader_with_too_little_room_is_told() {
        let (mut mem, mut tx, mut rx) = pair(64, false);
        tx.write(&mut mem, b"twelve bytes").unwrap();
        let mut out = [0u8; 4];
        assert_eq!(rx.read(&mut mem, &mut out), Err(PbufError::NoMem));
        let mut out = [0u8; 12];
        assert_eq!(rx.read(&mut mem, &mut out), Ok(12));
    }

    #[test]
    fn an_index_the_other_end_cant_have_written_is_refused() {
        let (mut mem, mut tx, mut rx) = pair(64, false);
        let mut out = [0u8; 64];
        // The writer's index past the end, or not a word.
        mem.0[1] = 56;
        assert_eq!(rx.read(&mut mem, &mut out), Err(PbufError::Invalid));
        mem.0[1] = 6;
        assert_eq!(rx.read(&mut mem, &mut out), Err(PbufError::Invalid));
        mem.0[1] = 0;
        // The reader's, likewise.
        mem.0[0] = 1000;
        assert_eq!(tx.write(&mut mem, b"x"), Err(PbufError::Invalid));
        mem.0[0] = 0;
        assert_eq!(tx.write(&mut mem, b"x"), Ok(1));
    }

    #[test]
    fn a_length_longer_than_whats_written_is_not_read() {
        let (mut mem, mut tx, mut rx) = pair(64, false);
        tx.write(&mut mem, b"abc").unwrap();
        // The other end says the packet is 40 bytes, with 8 written.
        mem.0[2] = u32::from_ne_bytes([0, 40, 0, 0]);
        let mut out = [0u8; 64];
        assert_eq!(rx.read(&mut mem, &mut out), Err(PbufError::Again));
    }

    #[test]
    fn the_first_packet_is_seen_without_being_taken() {
        let (mut mem, mut tx, mut rx) = pair(64, true);
        let mut out = [0u8; 16];
        assert_eq!(
            rx.initial(&mut mem, &mut out),
            Err(PbufError::Invalid),
            "nothing written yet"
        );
        tx.write(&mut mem, b"magic").unwrap();
        assert_eq!(rx.initial(&mut mem, &mut out), Ok(5));
        assert_eq!(&out[..5], b"magic");
        assert_eq!(rx.read(&mut mem, &mut out), Ok(5));
        assert_eq!(
            rx.initial(&mut mem, &mut out),
            Err(PbufError::Invalid),
            "it's been read"
        );
    }

    #[test]
    fn the_handshake_word_is_after_the_readers_index() {
        let (mut mem, tx, _) = pair(64, true);
        tx.handshake_write(&mut mem, 0x0002_0001);
        assert_eq!(mem.0[1], 0x0002_0001);
        assert_eq!(tx.handshake_read(&mut mem), 0x0002_0001);
    }
}
