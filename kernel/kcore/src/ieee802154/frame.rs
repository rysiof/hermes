//! IEEE 802.15.4-2006's MAC frames: the frame control field, the sequence number, the addressing fields and
//! the FCS, which is ITU-T's CRC-16 with the bits of each byte taken lowest first and nothing to start with
//! (CRC-16/KERMIT), sent low byte first. A frame here is a PSDU, from the frame control field to the FCS: the
//! PHR, its length, is the radio's business.
//!
//! Addresses go on the air lowest byte first, both kinds. An extended address is kept here as the EUI-64 reads,
//! its first byte the most significant, so it's reversed on the way out and back.

/// The largest PSDU: aMaxPHYPacketSize.
pub const MAX_PSDU: usize = 127;
/// The FCS's length.
pub const FCS_LEN: usize = 2;
/// The PAN ID and short address that mean everyone.
pub const BROADCAST: u16 = 0xffff;
/// A short address that says the device has none and uses its extended one.
pub const NO_SHORT: u16 = 0xfffe;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FrameType {
    Beacon,
    Data,
    Ack,
    Command,
}

impl FrameType {
    fn bits(self) -> u16 {
        match self {
            FrameType::Beacon => 0,
            FrameType::Data => 1,
            FrameType::Ack => 2,
            FrameType::Command => 3,
        }
    }

    fn from_bits(bits: u16) -> Option<Self> {
        Some(match bits {
            0 => FrameType::Beacon,
            1 => FrameType::Data,
            2 => FrameType::Ack,
            3 => FrameType::Command,
            _ => return None,
        })
    }
}

/// A device's address, or none.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum Address {
    None,
    Short(u16),
    /// The EUI-64, as it reads: its first byte is the most significant.
    Extended(u64),
}

impl Address {
    fn mode(self) -> u16 {
        match self {
            Address::None => 0,
            Address::Short(_) => 2,
            Address::Extended(_) => 3,
        }
    }

    fn len(self) -> usize {
        match self {
            Address::None => 0,
            Address::Short(_) => 2,
            Address::Extended(_) => 8,
        }
    }

    pub fn is_broadcast(self) -> bool {
        self == Address::Short(BROADCAST)
    }
}

const FCF_SECURITY: u16 = 1 << 3;
const FCF_PENDING: u16 = 1 << 4;
const FCF_ACK_REQUEST: u16 = 1 << 5;
const FCF_PAN_COMPRESSION: u16 = 1 << 6;
const FCF_DST_SHIFT: u16 = 10;
const FCF_VERSION_SHIFT: u16 = 12;
const FCF_SRC_SHIFT: u16 = 14;

/// A frame's MAC header: everything up to the payload.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Header {
    pub frame_type: FrameType,
    pub security: bool,
    pub pending: bool,
    pub ack_request: bool,
    /// 0 for 2003's frames, 1 for 2006's.
    pub version: u8,
    pub seq: u8,
    /// The destination's PAN, if there's a destination address.
    pub dst_pan: Option<u16>,
    pub dst: Address,
    /// The source's PAN, which is the destination's when both addresses are there and it's left out.
    pub src_pan: Option<u16>,
    pub src: Address,
}

/// What's wrong with a frame.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FrameError {
    /// Shorter than its header says, or longer than a PSDU can be.
    Length,
    /// Its FCS isn't the CRC of the rest.
    Fcs,
    /// A frame type, frame version or addressing mode 802.15.4-2006 doesn't have.
    Reserved,
    /// Not enough room to write it.
    NoRoom,
}

/// CRC-16/KERMIT, which the FCS is.
pub fn fcs(data: &[u8]) -> u16 {
    let mut crc: u16 = 0;
    for &byte in data {
        crc ^= u16::from(byte);
        for _ in 0..8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0x8408 } else { crc >> 1 };
        }
    }
    crc
}

/// Whether a PSDU's last two bytes are the FCS of the rest.
pub fn fcs_ok(psdu: &[u8]) -> bool {
    let Some(body) = psdu.len().checked_sub(FCS_LEN) else {
        return false;
    };
    fcs(&psdu[..body]).to_le_bytes() == psdu[body..]
}

fn put_address(out: &mut [u8], address: Address) {
    match address {
        Address::None => {}
        Address::Short(short) => out[..2].copy_from_slice(&short.to_le_bytes()),
        Address::Extended(ext) => out[..8].copy_from_slice(&ext.to_le_bytes()),
    }
}

fn get_address(mode: u16, data: &[u8]) -> Option<(Address, usize)> {
    Some(match mode {
        0 => (Address::None, 0),
        2 => (Address::Short(u16::from_le_bytes(data.get(..2)?.try_into().ok()?)), 2),
        3 => (
            Address::Extended(u64::from_le_bytes(data.get(..8)?.try_into().ok()?)),
            8,
        ),
        _ => return None,
    })
}

impl Header {
    /// A data frame from `src` on `pan` to `dst`, asking for an acknowledgement if it's to one device.
    pub fn data(seq: u8, pan: u16, dst: Address, src: Address) -> Self {
        Header {
            frame_type: FrameType::Data,
            security: false,
            pending: false,
            ack_request: dst != Address::None && !dst.is_broadcast(),
            version: 0,
            seq,
            dst_pan: (dst != Address::None).then_some(pan),
            dst,
            src_pan: (src != Address::None).then_some(pan),
            src,
        }
    }

    /// Whether the source's PAN is left out, as it's the destination's.
    fn pan_compressed(&self) -> bool {
        self.dst != Address::None && self.src != Address::None && self.src_pan == self.dst_pan
    }

    /// How long the header is.
    #[allow(clippy::len_without_is_empty)]
    pub fn len(&self) -> usize {
        let pans =
            usize::from(self.dst != Address::None) + usize::from(self.src != Address::None && !self.pan_compressed());
        3 + 2 * pans + self.dst.len() + self.src.len()
    }

    /// Writes the header, and returns its length.
    pub fn write(&self, out: &mut [u8]) -> Result<usize, FrameError> {
        let length = self.len();
        if out.len() < length {
            return Err(FrameError::NoRoom);
        }
        let mut fcf = self.frame_type.bits()
            | self.dst.mode() << FCF_DST_SHIFT
            | u16::from(self.version & 3) << FCF_VERSION_SHIFT
            | self.src.mode() << FCF_SRC_SHIFT;
        if self.security {
            fcf |= FCF_SECURITY;
        }
        if self.pending {
            fcf |= FCF_PENDING;
        }
        if self.ack_request {
            fcf |= FCF_ACK_REQUEST;
        }
        if self.pan_compressed() {
            fcf |= FCF_PAN_COMPRESSION;
        }
        out[..2].copy_from_slice(&fcf.to_le_bytes());
        out[2] = self.seq;
        let mut at = 3;
        if self.dst != Address::None {
            out[at..at + 2].copy_from_slice(&self.dst_pan.unwrap_or(BROADCAST).to_le_bytes());
            at += 2;
            put_address(&mut out[at..], self.dst);
            at += self.dst.len();
        }
        if self.src != Address::None {
            if !self.pan_compressed() {
                out[at..at + 2].copy_from_slice(&self.src_pan.unwrap_or(BROADCAST).to_le_bytes());
                at += 2;
            }
            put_address(&mut out[at..], self.src);
            at += self.src.len();
        }
        Ok(at)
    }

    /// Reads the header at the front of a PSDU, without its FCS, and says where its payload starts.
    pub fn parse(body: &[u8]) -> Result<(Header, usize), FrameError> {
        if body.len() < 3 {
            return Err(FrameError::Length);
        }
        let fcf = u16::from_le_bytes([body[0], body[1]]);
        let frame_type = FrameType::from_bits(fcf & 7).ok_or(FrameError::Reserved)?;
        let version = ((fcf >> FCF_VERSION_SHIFT) & 3) as u8;
        if version > 1 {
            return Err(FrameError::Reserved);
        }
        let dst_mode = (fcf >> FCF_DST_SHIFT) & 3;
        let src_mode = (fcf >> FCF_SRC_SHIFT) & 3;
        if dst_mode == 1 || src_mode == 1 {
            return Err(FrameError::Reserved);
        }
        let compressed = fcf & FCF_PAN_COMPRESSION != 0;
        let mut at = 3;
        let pan = |at: &mut usize| -> Result<u16, FrameError> {
            let bytes = body.get(*at..*at + 2).ok_or(FrameError::Length)?;
            *at += 2;
            Ok(u16::from_le_bytes([bytes[0], bytes[1]]))
        };
        let dst_pan = if dst_mode != 0 { Some(pan(&mut at)?) } else { None };
        let (dst, length) = get_address(dst_mode, &body[at..]).ok_or(FrameError::Length)?;
        at += length;
        let src_pan = if src_mode == 0 {
            None
        } else if compressed {
            // Left out as it's the destination's; with no destination, there's nothing to take it from.
            Some(dst_pan.ok_or(FrameError::Reserved)?)
        } else {
            Some(pan(&mut at)?)
        };
        let (src, length) = get_address(src_mode, &body[at..]).ok_or(FrameError::Length)?;
        at += length;
        Ok((
            Header {
                frame_type,
                security: fcf & FCF_SECURITY != 0,
                pending: fcf & FCF_PENDING != 0,
                ack_request: fcf & FCF_ACK_REQUEST != 0,
                version,
                seq: body[2],
                dst_pan,
                dst,
                src_pan,
                src,
            },
            at,
        ))
    }
}

/// A frame that's been checked: its header, and where its payload is in the PSDU.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Frame<'a> {
    pub header: Header,
    pub payload: &'a [u8],
}

impl<'a> Frame<'a> {
    /// Reads a whole PSDU, FCS and all, which has to be right.
    pub fn parse(psdu: &'a [u8]) -> Result<Self, FrameError> {
        if psdu.len() > MAX_PSDU || psdu.len() < 3 + FCS_LEN {
            return Err(FrameError::Length);
        }
        if !fcs_ok(psdu) {
            return Err(FrameError::Fcs);
        }
        let body = &psdu[..psdu.len() - FCS_LEN];
        let (header, at) = Header::parse(body)?;
        Ok(Frame {
            header,
            payload: &body[at..],
        })
    }
}

/// Writes a whole PSDU: the header, the payload and the FCS. Returns its length.
pub fn write(out: &mut [u8], header: &Header, payload: &[u8]) -> Result<usize, FrameError> {
    let length = header.len() + payload.len() + FCS_LEN;
    if length > MAX_PSDU {
        return Err(FrameError::Length);
    }
    if out.len() < length {
        return Err(FrameError::NoRoom);
    }
    let at = header.write(out)?;
    out[at..at + payload.len()].copy_from_slice(payload);
    seal(&mut out[..length]);
    Ok(length)
}

/// Puts the FCS of all but the last two bytes in those two.
pub fn seal(psdu: &mut [u8]) {
    let body = psdu.len() - FCS_LEN;
    let check = fcs(&psdu[..body]);
    psdu[body..].copy_from_slice(&check.to_le_bytes());
}

/// The length of an acknowledgement: frame control, sequence number and FCS.
pub const ACK_LEN: usize = 5;

/// An immediate acknowledgement of `seq`.
pub fn ack(seq: u8, pending: bool) -> [u8; ACK_LEN] {
    let fcf = FrameType::Ack.bits() | if pending { FCF_PENDING } else { 0 };
    let mut out = [0; ACK_LEN];
    out[..2].copy_from_slice(&fcf.to_le_bytes());
    out[2] = seq;
    seal(&mut out);
    out
}

/// The sequence number a PSDU acknowledges, if it's a good acknowledgement.
pub fn acked_seq(psdu: &[u8]) -> Option<u8> {
    if psdu.len() != ACK_LEN || !fcs_ok(psdu) {
        return None;
    }
    let fcf = u16::from_le_bytes([psdu[0], psdu[1]]);
    (FrameType::from_bits(fcf & 7) == Some(FrameType::Ack)).then_some(psdu[2])
}
