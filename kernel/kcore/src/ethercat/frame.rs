//! EtherCAT frames and datagrams, ETG.1000.4 §5: an Ethernet frame of EtherType 0x88A4, a 2-byte header of
//! length and type, and datagrams each of a command, an index, an address, a length, data and a working
//! counter that every slave that does what the datagram asks adds to.

/// EtherCAT's EtherType.
pub const ETHERTYPE: u16 = 0x88a4;
/// The Ethernet header, and EtherCAT's after it.
pub const ETHERNET_HEADER: usize = 14;
pub const HEADER: usize = ETHERNET_HEADER + 2;
/// A datagram's header, and the working counter that ends it.
pub const DATAGRAM_HEADER: usize = 10;
pub const WKC: usize = 2;
/// The shortest Ethernet frame, without its checksum, and the longest.
pub const MIN_FRAME: usize = 60;
pub const MAX_FRAME: usize = 1514;
/// Where a frame goes: every slave's on the line, so it's broadcast.
pub const BROADCAST: [u8; 6] = [0xff; 6];

/// The commands, ETG.1000.4 table 13.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum Command {
    Nop = 0,
    /// Auto-increment physical read, write and both: the slave at a position, counted from 0 as -position.
    Aprd = 1,
    Apwr = 2,
    Aprw = 3,
    /// Configured address physical: the slave with that station address.
    Fprd = 4,
    Fpwr = 5,
    Fprw = 6,
    /// Broadcast: every slave, a read ORed together.
    Brd = 7,
    Bwr = 8,
    Brw = 9,
    /// Logical, through each slave's FMMUs.
    Lrd = 10,
    Lwr = 11,
    Lrw = 12,
    /// Read by one, written by every other: how a reference clock's time goes round.
    Armw = 13,
    Frmw = 14,
}

impl Command {
    pub fn from_u8(byte: u8) -> Option<Self> {
        use Command::*;
        [
            Nop, Aprd, Apwr, Aprw, Fprd, Fpwr, Fprw, Brd, Bwr, Brw, Lrd, Lwr, Lrw, Armw, Frmw,
        ]
        .get(usize::from(byte))
        .copied()
    }
}

/// A physical address: a slave's, by position or station address, and a register.
pub const fn physical(slave: u16, register: u16) -> u32 {
    (register as u32) << 16 | slave as u32
}

/// The auto-increment address of the slave at a position, which each slave before it adds one to.
pub const fn position(position: u16) -> u16 {
    0u16.wrapping_sub(position)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FrameError {
    /// More than a frame holds.
    TooLong,
    /// Not EtherCAT, or not of type 1, or shorter than it says.
    NotEtherCat,
    /// Its datagrams run past its length.
    Malformed,
}

/// Puts datagrams in a frame, one after another, each saying there's another until the last.
pub struct FrameBuilder<'a> {
    buffer: &'a mut [u8],
    length: usize,
    last: Option<usize>,
}

impl<'a> FrameBuilder<'a> {
    /// A frame from this address to every slave.
    pub fn new(buffer: &'a mut [u8], source: [u8; 6]) -> Self {
        buffer[..6].copy_from_slice(&BROADCAST);
        buffer[6..12].copy_from_slice(&source);
        buffer[12..14].copy_from_slice(&ETHERTYPE.to_be_bytes());
        Self {
            buffer,
            length: HEADER,
            last: None,
        }
    }

    /// Adds a datagram, with `data` to write or zeros to be read into, and returns where its data starts.
    pub fn push(&mut self, command: Command, index: u8, address: u32, data: &[u8]) -> Result<usize, FrameError> {
        let at = self.length;
        let end = at + DATAGRAM_HEADER + data.len() + WKC;
        if end > self.buffer.len().min(MAX_FRAME) || data.len() > 0x7ff {
            return Err(FrameError::TooLong);
        }
        if let Some(last) = self.last {
            // The one before has another after it now: bit 15 of its length.
            self.buffer[last + 7] |= 0x80;
        }
        let frame = &mut self.buffer[at..end];
        frame[0] = command as u8;
        frame[1] = index;
        frame[2..6].copy_from_slice(&address.to_le_bytes());
        frame[6..8].copy_from_slice(&(data.len() as u16).to_le_bytes());
        frame[8..10].fill(0);
        frame[10..10 + data.len()].copy_from_slice(data);
        frame[10 + data.len()..].fill(0);
        self.last = Some(at);
        self.length = end;
        Ok(at + DATAGRAM_HEADER)
    }

    /// The frame's length, with its EtherCAT header and padding to Ethernet's least.
    pub fn finish(self) -> usize {
        let body = (self.length - HEADER) as u16;
        self.buffer[14..16].copy_from_slice(&(body | 0x1000).to_le_bytes());
        let length = self.length.max(MIN_FRAME);
        self.buffer[self.length..length].fill(0);
        length
    }
}

/// One datagram of a frame that's come back.
#[derive(Clone, Copy, Debug)]
pub struct Datagram<'a> {
    pub command: u8,
    pub index: u8,
    pub address: u32,
    pub data: &'a [u8],
    pub wkc: u16,
}

/// The datagrams of an EtherCAT frame, in order, or why it isn't one.
pub fn datagrams<'a>(frame: &'a [u8], each: &mut dyn FnMut(Datagram<'a>)) -> Result<(), FrameError> {
    if frame.len() < HEADER || frame[12..14] != ETHERTYPE.to_be_bytes() {
        return Err(FrameError::NotEtherCat);
    }
    let header = u16::from_le_bytes([frame[14], frame[15]]);
    let end = HEADER + usize::from(header & 0x7ff);
    if header >> 12 != 1 || end > frame.len() {
        return Err(FrameError::NotEtherCat);
    }
    let mut at = HEADER;
    loop {
        let head = frame.get(at..at + DATAGRAM_HEADER).ok_or(FrameError::Malformed)?;
        let flags = u16::from_le_bytes([head[6], head[7]]);
        let size = usize::from(flags & 0x7ff);
        let wkc_at = at + DATAGRAM_HEADER + size;
        if wkc_at + WKC > end {
            return Err(FrameError::Malformed);
        }
        each(Datagram {
            command: head[0],
            index: head[1],
            address: u32::from_le_bytes([head[2], head[3], head[4], head[5]]),
            data: &frame[at + DATAGRAM_HEADER..wkc_at],
            wkc: u16::from_le_bytes([frame[wkc_at], frame[wkc_at + 1]]),
        });
        if flags & 0x8000 == 0 {
            return Ok(());
        }
        at = wkc_at + WKC;
    }
}

/// Whether a frame that's come is the answer to the one sent with this first index from this address: the
/// slaves' processing has it back with the second bit of its source address set, as ETG.1000.4 has port 0 do,
/// so that one that went nowhere, such as a frame echoed by a switch, isn't taken for an answer. So the
/// master sends from an address with that bit clear.
pub fn is_answer(frame: &[u8], source: [u8; 6], index: u8) -> bool {
    let mut first = None;
    if datagrams(frame, &mut |datagram| {
        first.get_or_insert(datagram.index);
    })
    .is_err()
    {
        return false;
    }
    let mut processed = source;
    processed[0] |= 0x02;
    first == Some(index) && frame[6..12] == processed && source != processed
}

#[cfg(test)]
mod tests {
    use super::*;

    const SOURCE: [u8; 6] = [0x50, 0x54, 0x00, 0x12, 0x34, 0x56];

    #[test]
    fn a_frame_as_etg_1000_4_lays_it_out() {
        let mut buffer = [0xaa; 128];
        let mut builder = FrameBuilder::new(&mut buffer, SOURCE);
        assert_eq!(builder.push(Command::Brd, 0x11, physical(0, 0x0130), &[0, 0]), Ok(26));
        assert_eq!(
            builder.push(Command::Fpwr, 0x12, physical(0x1001, 0x0120), &[0x02, 0x00]),
            Ok(40)
        );
        assert_eq!(builder.finish(), 60);
        #[rustfmt::skip]
        let wanted: [u8; 44] = [
            0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x50, 0x54, 0x00, 0x12, 0x34, 0x56, 0x88, 0xa4,
            // 28 bytes of datagrams, type 1.
            0x1c, 0x10,
            // BRD, index 0x11, address 0:0x0130, 2 bytes with another after it, IRQ, data, WKC.
            0x07, 0x11, 0x00, 0x00, 0x30, 0x01, 0x02, 0x80, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            // FPWR to 0x1001's AL control: PREOP.
            0x05, 0x12, 0x01, 0x10, 0x20, 0x01, 0x02, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00,
        ];
        assert_eq!(&buffer[..44], &wanted);
        assert!(buffer[44..60].iter().all(|byte| *byte == 0), "padded");
    }

    #[test]
    fn datagrams_are_read_back_with_their_counts() {
        let mut buffer = [0; 128];
        let mut builder = FrameBuilder::new(&mut buffer, SOURCE);
        builder.push(Command::Lrw, 7, 0x0001_0000, &[1, 2, 3]).unwrap();
        builder
            .push(Command::Frmw, 8, physical(0x1000, 0x0910), &[0; 8])
            .unwrap();
        let length = builder.finish();
        buffer[16 + 13] = 3;
        let mut seen = std::vec::Vec::new();
        datagrams(&buffer[..length], &mut |datagram| {
            seen.push((datagram.command, datagram.index, datagram.data.len(), datagram.wkc))
        })
        .unwrap();
        assert_eq!(seen, [(12, 7, 3, 0x0003), (14, 8, 8, 0)]);
    }

    #[test]
    fn what_isnt_ethercat_or_runs_past_its_length_is_refused() {
        let mut buffer = [0; 64];
        let length = {
            let mut builder = FrameBuilder::new(&mut buffer, SOURCE);
            builder.push(Command::Brd, 1, 0, &[0, 0]).unwrap();
            builder.finish()
        };
        let mut other = buffer;
        other[12..14].copy_from_slice(&0x0800u16.to_be_bytes());
        assert_eq!(datagrams(&other[..length], &mut |_| {}), Err(FrameError::NotEtherCat));
        let mut long = buffer;
        long[16 + 6] = 40;
        assert_eq!(datagrams(&long[..length], &mut |_| {}), Err(FrameError::Malformed));
        let mut more = buffer;
        more[16 + 7] |= 0x80;
        assert_eq!(
            datagrams(&more[..length], &mut |_| {}),
            Err(FrameError::Malformed),
            "more said, and none"
        );
        assert_eq!(datagrams(&buffer[..10], &mut |_| {}), Err(FrameError::NotEtherCat));
    }

    #[test]
    fn only_a_frame_the_slaves_had_is_an_answer() {
        let mut buffer = [0; 64];
        let length = {
            let mut builder = FrameBuilder::new(&mut buffer, SOURCE);
            builder.push(Command::Brd, 9, 0, &[0, 0]).unwrap();
            builder.finish()
        };
        assert!(!is_answer(&buffer[..length], SOURCE, 9), "as it went out");
        buffer[6] |= 0x02;
        assert!(is_answer(&buffer[..length], SOURCE, 9));
        assert!(!is_answer(&buffer[..length], SOURCE, 10), "another index");
    }

    #[test]
    fn positions_count_down_from_zero() {
        assert_eq!(position(0), 0);
        assert_eq!(position(1), 0xffff);
        assert_eq!(position(3), 0xfffd);
        assert_eq!(physical(position(2), 0x0010), 0x0010_fffe);
        assert_eq!(Command::from_u8(12), Some(Command::Lrw));
        assert_eq!(Command::from_u8(15), None);
    }

    #[test]
    fn a_frame_too_long_is_refused() {
        let mut buffer = [0; MAX_FRAME];
        let mut builder = FrameBuilder::new(&mut buffer, SOURCE);
        assert_eq!(builder.push(Command::Lrw, 0, 0, &[0; 1500]), Err(FrameError::TooLong));
        assert!(builder.push(Command::Lrw, 0, 0, &[0; 1486]).is_ok());
    }
}
