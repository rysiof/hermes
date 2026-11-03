//! DroneCAN, which was UAVCAN v0: what's in a frame's identifier and its last byte, how a transfer longer
//! than a frame is split and put back together, and the bit-level encoding of the few data types a node
//! needs. Written from the UAVCAN v0 specification and what libcanard does where the specification leaves
//! room, and checked against frames that pydronecan made.
//!
//! A transfer is a message, which goes to everyone, or a service request or response, which goes to one
//! node. Its identifier has 29 bits:
//!
//! | Bits | Message | Anonymous message | Service |
//! |---|---|---|---|
//! | 28 to 24 | Priority | Priority | Priority |
//! | 23 to 8 | Data type | Discriminator (23 to 10), data type's low bits (9, 8) | Data type (23 to 16), request (15), destination (14 to 8) |
//! | 7 | 0 | 0 | 1 |
//! | 6 to 0 | Source | 0 | Source |
//!
//! Each frame ends with a tail byte: start of transfer, end of transfer, a toggle that alternates from 0, and
//! a 5-bit transfer ID. One that takes more than a frame starts with a CRC-16-CCITT-FALSE, little endian,
//! of the payload, seeded with the CRC of the data type's 64-bit signature, so that two ends that disagree
//! about what a type is find out.

use crate::crc::crc16_itu_t;

/// A data type: its number and the signature of its definition.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct DataType {
    pub id: u16,
    pub signature: u64,
}

impl DataType {
    /// What a multi-frame transfer's CRC starts from: the CRC of the signature, least significant byte first.
    pub fn crc_seed(&self) -> u16 {
        crc16_itu_t(0xffff, &self.signature.to_le_bytes())
    }

    /// The CRC of a whole transfer's payload, as it goes in the first frame.
    pub fn transfer_crc(&self, payload: &[u8]) -> u16 {
        crc16_itu_t(self.crc_seed(), payload)
    }
}

/// `uavcan.protocol.NodeStatus`, which every node sends at least once a second.
pub const NODE_STATUS: DataType = DataType {
    id: 341,
    signature: 0x0f08_68d0_c1a7_c6f1,
};
/// `uavcan.protocol.GetNodeInfo`, a service.
pub const GET_NODE_INFO: DataType = DataType {
    id: 1,
    signature: 0xee46_8a81_21c4_6a9e,
};
/// `uavcan.equipment.esc.RawCommand`: what each ESC is to do, from -8192 to 8191.
pub const ESC_RAW_COMMAND: DataType = DataType {
    id: 1030,
    signature: 0x217f_5c87_d7ec_951d,
};

/// Node IDs go from 1 to 127. 0 is a node that hasn't got one yet, and can only send anonymous messages.
pub const MAX_NODE_ID: u8 = 127;
/// The lowest priority, which pydronecan uses unless told.
pub const PRIORITY_LOWEST: u8 = 31;
/// How long the frames of one transfer can take, by libcanard's default.
pub const TRANSFER_TIMEOUT_MS: u64 = 2000;
/// A frame holds this much payload, after its tail byte.
pub const FRAME_PAYLOAD: usize = 7;

/// What a transfer is and where it's going.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Message,
    /// A message from a node with no ID, which carries only two bits of its data type, and a
    /// discriminator to tell senders apart.
    Anonymous {
        discriminator: u16,
    },
    Request {
        destination: u8,
    },
    Response {
        destination: u8,
    },
}

/// A frame's identifier, taken apart.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Header {
    pub priority: u8,
    /// Only the low two bits for an anonymous message, and eight for a service.
    pub data_type: u16,
    pub kind: Kind,
    pub source: u8,
}

/// Why something couldn't be encoded.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum EncodeError {
    /// A priority, node ID, data type or value too big for its field.
    OutOfRange,
    /// Not enough room for it.
    TooLong,
}

impl Header {
    pub const fn message(priority: u8, data_type: u16, source: u8) -> Self {
        Self {
            priority,
            data_type,
            kind: Kind::Message,
            source,
        }
    }

    /// The 29 bits of identifier.
    pub fn id(&self) -> Result<u32, EncodeError> {
        let node_ok = |node: u8| (1..=MAX_NODE_ID).contains(&node);
        if self.priority > PRIORITY_LOWEST {
            return Err(EncodeError::OutOfRange);
        }
        let common = u32::from(self.priority) << 24;
        match self.kind {
            Kind::Message => {
                if !node_ok(self.source) {
                    return Err(EncodeError::OutOfRange);
                }
                Ok(common | u32::from(self.data_type) << 8 | u32::from(self.source))
            }
            Kind::Anonymous { discriminator } => {
                if self.source != 0 || discriminator > 0x3fff || self.data_type > 3 {
                    return Err(EncodeError::OutOfRange);
                }
                Ok(common | u32::from(discriminator) << 10 | u32::from(self.data_type) << 8)
            }
            Kind::Request { destination } | Kind::Response { destination } => {
                if !node_ok(self.source) || !node_ok(destination) || self.data_type > 0xff {
                    return Err(EncodeError::OutOfRange);
                }
                let request = matches!(self.kind, Kind::Request { .. });
                Ok(common
                    | u32::from(self.data_type) << 16
                    | u32::from(request) << 15
                    | u32::from(destination) << 8
                    | 1 << 7
                    | u32::from(self.source))
            }
        }
    }

    /// Takes an identifier apart. Any 29 bits mean something.
    pub fn from_id(id: u32) -> Self {
        let priority = (id >> 24 & 0x1f) as u8;
        let source = (id & 0x7f) as u8;
        if id & 1 << 7 != 0 {
            let destination = (id >> 8 & 0x7f) as u8;
            Self {
                priority,
                data_type: (id >> 16 & 0xff) as u16,
                kind: if id & 1 << 15 != 0 {
                    Kind::Request { destination }
                } else {
                    Kind::Response { destination }
                },
                source,
            }
        } else if source == 0 {
            Self {
                priority,
                data_type: (id >> 8 & 0x3) as u16,
                kind: Kind::Anonymous {
                    discriminator: (id >> 10 & 0x3fff) as u16,
                },
                source,
            }
        } else {
            Self {
                priority,
                data_type: (id >> 8 & 0xffff) as u16,
                kind: Kind::Message,
                source,
            }
        }
    }

    /// The node a service transfer is for, if it's one.
    pub const fn destination(&self) -> Option<u8> {
        match self.kind {
            Kind::Request { destination } | Kind::Response { destination } => Some(destination),
            _ => None,
        }
    }
}

/// A frame's last byte.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Tail {
    pub start: bool,
    pub end: bool,
    pub toggle: bool,
    pub transfer_id: u8,
}

impl Tail {
    pub const fn from_byte(byte: u8) -> Self {
        Self {
            start: byte & 0x80 != 0,
            end: byte & 0x40 != 0,
            toggle: byte & 0x20 != 0,
            transfer_id: byte & 0x1f,
        }
    }

    pub const fn byte(&self) -> u8 {
        (self.start as u8) << 7 | (self.end as u8) << 6 | (self.toggle as u8) << 5 | self.transfer_id & 0x1f
    }
}

/// The frames of one transfer, in order, each as the bytes of its data field.
pub struct Frames<'a> {
    payload: &'a [u8],
    crc: Option<[u8; 2]>,
    at: usize,
    toggle: bool,
    transfer_id: u8,
    first: bool,
}

/// Splits a transfer's payload into frames. Anything over seven bytes takes several, with the CRC first.
pub fn frames<'a>(data_type: &DataType, transfer_id: u8, payload: &'a [u8]) -> Frames<'a> {
    let crc = (payload.len() > FRAME_PAYLOAD).then(|| data_type.transfer_crc(payload).to_le_bytes());
    Frames {
        payload,
        crc,
        at: 0,
        toggle: false,
        transfer_id: transfer_id & 0x1f,
        first: true,
    }
}

/// One frame's data: up to eight bytes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct FrameData {
    pub length: u8,
    pub data: [u8; 8],
}

impl FrameData {
    pub fn bytes(&self) -> &[u8] {
        &self.data[..usize::from(self.length)]
    }
}

impl Iterator for Frames<'_> {
    type Item = FrameData;

    fn next(&mut self) -> Option<FrameData> {
        if !self.first && self.at >= self.payload.len() {
            return None;
        }
        let mut data = [0; 8];
        let mut length = 0;
        if self.first
            && let Some(crc) = self.crc
        {
            data[..2].copy_from_slice(&crc);
            length = 2;
        }
        let take = (FRAME_PAYLOAD - length).min(self.payload.len() - self.at);
        data[length..length + take].copy_from_slice(&self.payload[self.at..self.at + take]);
        length += take;
        self.at += take;
        data[length] = Tail {
            start: self.first,
            end: self.at >= self.payload.len(),
            toggle: self.toggle,
            transfer_id: self.transfer_id,
        }
        .byte();
        self.first = false;
        self.toggle = !self.toggle;
        Some(FrameData {
            length: (length + 1) as u8,
            data,
        })
    }
}

/// Why a frame was turned away. The transfer it was part of, if any, is forgotten.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RxError {
    /// No data at all, so no tail byte; or a first frame of several too short to hold the CRC.
    Malformed,
    /// A frame in the middle of a transfer that hadn't started, or has been forgotten.
    NotStarted,
    /// The toggle wasn't the other way from the last frame's.
    Toggle,
    /// A frame of another transfer, in the middle of this one.
    TransferId,
    /// The frames took too long between the first and this.
    TimedOut,
    /// The whole payload's CRC isn't what the first frame said.
    Crc,
    /// More than a buffer holds.
    TooLong,
    /// Every slot for a transfer in progress is busy.
    NoSlot,
}

/// A whole transfer.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Transfer<'a> {
    pub header: Header,
    pub transfer_id: u8,
    pub payload: &'a [u8],
}

#[derive(Clone, Copy)]
struct Slot<const N: usize> {
    header: Header,
    transfer_id: u8,
    next_toggle: bool,
    started_ms: u64,
    crc: u16,
    length: usize,
    buffer: [u8; N],
}

/// Puts transfers back together from frames, `SLOTS` at once, each of up to `N` bytes, for node `local`: a
/// service transfer for any other node is none of its business. Transfers are told apart by their identifier,
/// so a transfer from each sender, of each type and kind, can be in progress at once.
pub struct Receiver<const SLOTS: usize, const N: usize> {
    local: u8,
    timeout_ms: u64,
    slots: [Option<Slot<N>>; SLOTS],
}

impl<const SLOTS: usize, const N: usize> Receiver<SLOTS, N> {
    pub const fn new(local: u8, timeout_ms: u64) -> Self {
        Self {
            local,
            timeout_ms,
            slots: [None; SLOTS],
        }
    }

    pub const fn local(&self) -> u8 {
        self.local
    }

    /// Takes a frame received `now_ms`. `signature_of` says what each transfer this node wants is, by its header,
    /// and `None` for what it doesn't. Returns the transfer if this frame finished one.
    pub fn accept<'a>(
        &'a mut self,
        id: u32,
        data: &'a [u8],
        now_ms: u64,
        signature_of: impl Fn(&Header) -> Option<DataType>,
    ) -> Result<Option<Transfer<'a>>, RxError> {
        let header = Header::from_id(id);
        if header
            .destination()
            .is_some_and(|destination| destination != self.local)
        {
            return Ok(None);
        }
        let Some(data_type) = signature_of(&header) else {
            return Ok(None);
        };
        let (&tail_byte, body) = data.split_last().ok_or(RxError::Malformed)?;
        let tail = Tail::from_byte(tail_byte);
        let timeout = self.timeout_ms;
        // Others' slots that have waited too long are free again. This one's is said to have, below.
        for slot in &mut self.slots {
            if slot.is_some_and(|slot| slot.header != header && now_ms.saturating_sub(slot.started_ms) > timeout) {
                *slot = None;
            }
        }
        let found = self
            .slots
            .iter()
            .position(|slot| slot.is_some_and(|slot| slot.header == header));
        if tail.start && tail.end {
            if tail.toggle {
                return Err(RxError::Toggle);
            }
            if let Some(index) = found {
                self.slots[index] = None;
            }
            return Ok(Some(Transfer {
                header,
                transfer_id: tail.transfer_id,
                payload: body,
            }));
        }
        if tail.start {
            if tail.toggle {
                return Err(RxError::Toggle);
            }
            if body.len() < 2 {
                return Err(RxError::Malformed);
            }
            // A new start ends whatever this sender had going, which it's given up on.
            let index = found
                .or_else(|| self.slots.iter().position(Option::is_none))
                .ok_or(RxError::NoSlot)?;
            let rest = &body[2..];
            if rest.len() > N {
                self.slots[index] = None;
                return Err(RxError::TooLong);
            }
            let mut slot = Slot {
                header,
                transfer_id: tail.transfer_id,
                next_toggle: true,
                started_ms: now_ms,
                crc: u16::from_le_bytes([body[0], body[1]]),
                length: rest.len(),
                buffer: [0; N],
            };
            slot.buffer[..rest.len()].copy_from_slice(rest);
            self.slots[index] = Some(slot);
            return Ok(None);
        }
        let index = found.ok_or(RxError::NotStarted)?;
        let Some(slot) = &mut self.slots[index] else {
            return Err(RxError::NotStarted);
        };
        let problem = if now_ms.saturating_sub(slot.started_ms) > timeout {
            Some(RxError::TimedOut)
        } else if tail.transfer_id != slot.transfer_id {
            Some(RxError::TransferId)
        } else if tail.toggle != slot.next_toggle {
            Some(RxError::Toggle)
        } else if slot.length + body.len() > N {
            Some(RxError::TooLong)
        } else {
            None
        };
        if let Some(problem) = problem {
            self.slots[index] = None;
            return Err(problem);
        }
        slot.buffer[slot.length..slot.length + body.len()].copy_from_slice(body);
        slot.length += body.len();
        slot.next_toggle = !slot.next_toggle;
        if !tail.end {
            return Ok(None);
        }
        let length = slot.length;
        let expected = slot.crc;
        let transfer_id = slot.transfer_id;
        if data_type.transfer_crc(&slot.buffer[..length]) != expected {
            self.slots[index] = None;
            return Err(RxError::Crc);
        }
        // It stays in its slot, done with, until the next start from the same place or the timeout, so that
        // what's returned can borrow it.
        let slot = self.slots[index].as_mut().map(|slot| {
            slot.started_ms = 0;
            slot.next_toggle = false;
            slot.transfer_id = 0xff;
            &slot.buffer[..length]
        });
        Ok(slot.map(|payload| Transfer {
            header,
            transfer_id,
            payload,
        }))
    }

    /// How many transfers are part way through.
    pub fn in_progress(&self) -> usize {
        self.slots
            .iter()
            .filter(|slot| slot.is_some_and(|slot| slot.transfer_id != 0xff))
            .count()
    }
}

/// Writes values a bit at a time, as UAVCAN v0 lays them out: each value's bytes least significant first,
/// the bits of those bytes most significant first, and a value that's not whole bytes taking the top bits of
/// its last.
pub struct BitWriter<'a> {
    out: &'a mut [u8],
    bit: usize,
}

impl<'a> BitWriter<'a> {
    pub fn new(out: &'a mut [u8]) -> Self {
        out.fill(0);
        Self { out, bit: 0 }
    }

    /// Bytes used, the last perhaps in part.
    pub const fn len(&self) -> usize {
        self.bit.div_ceil(8)
    }

    pub const fn is_empty(&self) -> bool {
        self.bit == 0
    }

    pub fn unsigned(&mut self, value: u64, bits: u32) -> Result<(), EncodeError> {
        if bits == 0 || bits > 64 || (bits < 64 && value >> bits != 0) {
            return Err(EncodeError::OutOfRange);
        }
        if self.bit + bits as usize > self.out.len() * 8 {
            return Err(EncodeError::TooLong);
        }
        let mut bytes = value.to_le_bytes();
        let count = bits.div_ceil(8) as usize;
        let spare = (8 - bits % 8) % 8;
        bytes[count - 1] <<= spare;
        for index in 0..bits as usize {
            if bytes[index / 8] & 0x80 >> (index % 8) != 0 {
                let at = self.bit + index;
                self.out[at / 8] |= 0x80 >> (at % 8);
            }
        }
        self.bit += bits as usize;
        Ok(())
    }

    pub fn signed(&mut self, value: i64, bits: u32) -> Result<(), EncodeError> {
        if bits == 0 || bits > 64 {
            return Err(EncodeError::OutOfRange);
        }
        let half = 1i128 << (bits - 1);
        if !(-half..half).contains(&i128::from(value)) {
            return Err(EncodeError::OutOfRange);
        }
        let mask = if bits == 64 { u64::MAX } else { (1 << bits) - 1 };
        self.unsigned(value as u64 & mask, bits)
    }

    pub fn bytes(&mut self, bytes: &[u8]) -> Result<(), EncodeError> {
        bytes.iter().try_for_each(|byte| self.unsigned(u64::from(*byte), 8))
    }
}

/// Reads what [`BitWriter`] wrote.
pub struct BitReader<'a> {
    data: &'a [u8],
    bit: usize,
}

impl<'a> BitReader<'a> {
    pub const fn new(data: &'a [u8]) -> Self {
        Self { data, bit: 0 }
    }

    pub const fn bits_left(&self) -> usize {
        self.data.len() * 8 - self.bit
    }

    /// `None` if there aren't that many bits left. A transfer cut short reads as zeros in Zephyr's and
    /// libcanard's, which hides it, so here it doesn't.
    pub fn unsigned(&mut self, bits: u32) -> Option<u64> {
        if bits == 0 || bits > 64 || self.bits_left() < bits as usize {
            return None;
        }
        let mut bytes = [0u8; 8];
        for index in 0..bits as usize {
            let at = self.bit + index;
            if self.data[at / 8] & 0x80 >> (at % 8) != 0 {
                bytes[index / 8] |= 0x80 >> (index % 8);
            }
        }
        let count = bits.div_ceil(8) as usize;
        bytes[count - 1] >>= (8 - bits % 8) % 8;
        self.bit += bits as usize;
        Some(u64::from_le_bytes(bytes))
    }

    pub fn signed(&mut self, bits: u32) -> Option<i64> {
        let value = self.unsigned(bits)?;
        let shift = 64 - bits;
        Some(((value << shift) as i64) >> shift)
    }

    pub fn u8(&mut self) -> Option<u8> {
        self.unsigned(8).map(|value| value as u8)
    }
}

/// How a node is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Health {
    Ok = 0,
    Warning = 1,
    Error = 2,
    Critical = 3,
}

impl Health {
    pub const fn from_bits(bits: u8) -> Self {
        match bits & 3 {
            0 => Self::Ok,
            1 => Self::Warning,
            2 => Self::Error,
            _ => Self::Critical,
        }
    }
}

/// What a node's doing. 4 to 6 aren't defined.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    Operational,
    Initialization,
    Maintenance,
    SoftwareUpdate,
    Offline,
    Reserved(u8),
}

impl Mode {
    pub const fn bits(self) -> u8 {
        match self {
            Self::Operational => 0,
            Self::Initialization => 1,
            Self::Maintenance => 2,
            Self::SoftwareUpdate => 3,
            Self::Offline => 7,
            Self::Reserved(bits) => bits & 7,
        }
    }

    pub const fn from_bits(bits: u8) -> Self {
        match bits & 7 {
            0 => Self::Operational,
            1 => Self::Initialization,
            2 => Self::Maintenance,
            3 => Self::SoftwareUpdate,
            7 => Self::Offline,
            other => Self::Reserved(other),
        }
    }
}

/// `uavcan.protocol.NodeStatus`: seven bytes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct NodeStatus {
    pub uptime_sec: u32,
    pub health: Health,
    pub mode: Mode,
    pub sub_mode: u8,
    pub vendor_specific_status_code: u16,
}

pub const NODE_STATUS_SIZE: usize = 7;

impl NodeStatus {
    fn write(&self, writer: &mut BitWriter) -> Result<(), EncodeError> {
        writer.unsigned(u64::from(self.uptime_sec), 32)?;
        writer.unsigned(self.health as u64, 2)?;
        writer.unsigned(u64::from(self.mode.bits()), 3)?;
        writer.unsigned(u64::from(self.sub_mode), 3)?;
        writer.unsigned(u64::from(self.vendor_specific_status_code), 16)
    }

    fn read(reader: &mut BitReader) -> Option<Self> {
        Some(Self {
            uptime_sec: reader.unsigned(32)? as u32,
            health: Health::from_bits(reader.unsigned(2)? as u8),
            mode: Mode::from_bits(reader.unsigned(3)? as u8),
            sub_mode: reader.unsigned(3)? as u8,
            vendor_specific_status_code: reader.unsigned(16)? as u16,
        })
    }

    pub fn encode(&self) -> Result<[u8; NODE_STATUS_SIZE], EncodeError> {
        let mut out = [0; NODE_STATUS_SIZE];
        self.write(&mut BitWriter::new(&mut out))?;
        Ok(out)
    }

    pub fn decode(payload: &[u8]) -> Option<Self> {
        Self::read(&mut BitReader::new(payload))
    }
}

/// `uavcan.protocol.SoftwareVersion`.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct SoftwareVersion {
    pub major: u8,
    pub minor: u8,
    /// Bit 0 says `vcs_commit` means something, and bit 1 `image_crc`.
    pub optional_field_flags: u8,
    pub vcs_commit: u32,
    pub image_crc: u64,
}

/// The most of a name GetNodeInfo has room for.
pub const MAX_NAME: usize = 80;
/// The most of a hardware certificate it has.
pub const MAX_CERTIFICATE: usize = 255;

/// What `uavcan.protocol.GetNodeInfo` answers: everything in it but the hardware's certificate of
/// authenticity, which is kept only as long as it is, as nothing here has one.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct NodeInfo {
    pub status: NodeStatus,
    pub software: SoftwareVersion,
    pub hardware_major: u8,
    pub hardware_minor: u8,
    pub unique_id: [u8; 16],
    pub certificate_length: u8,
    name: [u8; MAX_NAME],
    name_length: u8,
}

impl NodeInfo {
    /// Fails if the name's too long.
    pub fn new(
        status: NodeStatus,
        software: SoftwareVersion,
        hardware: (u8, u8),
        unique_id: [u8; 16],
        name: &str,
    ) -> Result<Self, EncodeError> {
        if name.len() > MAX_NAME {
            return Err(EncodeError::TooLong);
        }
        let mut stored = [0; MAX_NAME];
        stored[..name.len()].copy_from_slice(name.as_bytes());
        Ok(Self {
            status,
            software,
            hardware_major: hardware.0,
            hardware_minor: hardware.1,
            unique_id,
            certificate_length: 0,
            name: stored,
            name_length: name.len() as u8,
        })
    }

    /// The name, which is meant to be ASCII in reverse domain order, but may be anything.
    pub fn name(&self) -> &[u8] {
        &self.name[..usize::from(self.name_length)]
    }

    /// Encodes the response. The name is last, so it has no length before it: the transfer's end says.
    pub fn encode(&self, out: &mut [u8]) -> Result<usize, EncodeError> {
        let mut writer = BitWriter::new(out);
        self.status.write(&mut writer)?;
        writer.unsigned(u64::from(self.software.major), 8)?;
        writer.unsigned(u64::from(self.software.minor), 8)?;
        writer.unsigned(u64::from(self.software.optional_field_flags), 8)?;
        writer.unsigned(u64::from(self.software.vcs_commit), 32)?;
        writer.unsigned(self.software.image_crc, 64)?;
        writer.unsigned(u64::from(self.hardware_major), 8)?;
        writer.unsigned(u64::from(self.hardware_minor), 8)?;
        writer.bytes(&self.unique_id)?;
        // The certificate isn't last, so its length goes first: none.
        writer.unsigned(0, 8)?;
        writer.bytes(self.name())?;
        Ok(writer.len())
    }

    pub fn decode(payload: &[u8]) -> Option<Self> {
        let mut reader = BitReader::new(payload);
        let status = NodeStatus::read(&mut reader)?;
        let software = SoftwareVersion {
            major: reader.u8()?,
            minor: reader.u8()?,
            optional_field_flags: reader.u8()?,
            vcs_commit: reader.unsigned(32)? as u32,
            image_crc: reader.unsigned(64)?,
        };
        let hardware_major = reader.u8()?;
        let hardware_minor = reader.u8()?;
        let mut unique_id = [0; 16];
        for byte in &mut unique_id {
            *byte = reader.u8()?;
        }
        let certificate_length = reader.u8()?;
        for _ in 0..certificate_length {
            reader.u8()?;
        }
        let length = reader.bits_left() / 8;
        if length > MAX_NAME {
            return None;
        }
        let mut name = [0; MAX_NAME];
        for byte in &mut name[..length] {
            *byte = reader.u8()?;
        }
        Some(Self {
            status,
            software,
            hardware_major,
            hardware_minor,
            unique_id,
            certificate_length,
            name,
            name_length: length as u8,
        })
    }
}

/// The most ESCs a RawCommand can speak to.
pub const MAX_ESCS: usize = 20;
/// Each one's command, from full reverse to full forward.
pub const RAW_COMMAND_RANGE: core::ops::RangeInclusive<i16> = -8192..=8191;

/// `uavcan.equipment.esc.RawCommand`: an int14 for each ESC, in order, and nothing else, so the count is
/// what fits in the transfer.
pub fn encode_raw_command(commands: &[i16], out: &mut [u8]) -> Result<usize, EncodeError> {
    if commands.len() > MAX_ESCS {
        return Err(EncodeError::TooLong);
    }
    let mut writer = BitWriter::new(out);
    for command in commands {
        writer.signed(i64::from(*command), 14)?;
    }
    Ok(writer.len())
}

/// Each ESC's command, and how many there were.
pub fn decode_raw_command(payload: &[u8]) -> Option<([i16; MAX_ESCS], usize)> {
    let mut reader = BitReader::new(payload);
    let count = reader.bits_left() / 14;
    if count > MAX_ESCS {
        return None;
    }
    let mut commands = [0; MAX_ESCS];
    for command in &mut commands[..count] {
        *command = reader.signed(14)? as i16;
    }
    Some((commands, count))
}

#[cfg(test)]
mod tests {
    use super::*;

    // Every frame below was made by pydronecan 1.0.27, `dronecan.transport.Transfer(...).to_frames()`, from
    // its own DSDL, with nothing of this module's: an identifier and the frame's data, tail byte included.

    /// NodeStatus { uptime 12345, health WARNING, mode MAINTENANCE, sub mode 3, vendor 0xbeef } from node 10,
    /// transfer ID 7, priority 16.
    const NODE_STATUS_FRAME: (u32, &[u8]) = (0x1001_550a, &[0x39, 0x30, 0x00, 0x00, 0x53, 0xef, 0xbe, 0xc7]);
    /// An empty GetNodeInfo request from 20 to 10, transfer ID 3, priority 30.
    const REQUEST_FRAME: (u32, &[u8]) = (0x1e01_8a94, &[0xc3]);
    /// Its response, from 10 to 20: uptime 42, software 1.2 with commit 0x0824ddfe, hardware 3.4, unique ID 1
    /// to 16, named `org.hermes.flight`.
    const RESPONSE_FRAMES: [(u32, &[u8]); 9] = [
        (0x1e01_148a, &[0x14, 0x11, 0x2a, 0x00, 0x00, 0x00, 0x00, 0x83]),
        (0x1e01_148a, &[0x00, 0x00, 0x01, 0x02, 0x01, 0xfe, 0xdd, 0x23]),
        (0x1e01_148a, &[0x24, 0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x03]),
        (0x1e01_148a, &[0x00, 0x00, 0x00, 0x03, 0x04, 0x01, 0x02, 0x23]),
        (0x1e01_148a, &[0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x03]),
        (0x1e01_148a, &[0x0a, 0x0b, 0x0c, 0x0d, 0x0e, 0x0f, 0x10, 0x23]),
        (0x1e01_148a, &[0x00, 0x6f, 0x72, 0x67, 0x2e, 0x68, 0x65, 0x03]),
        (0x1e01_148a, &[0x72, 0x6d, 0x65, 0x73, 0x2e, 0x66, 0x6c, 0x23]),
        (0x1e01_148a, &[0x69, 0x67, 0x68, 0x74, 0x43]),
    ];
    /// RawCommand [0, 8191, -8192, 1234] from 10, transfer ID 31, priority 8.
    const RAW_FRAME: (u32, &[u8]) = (0x0804_060a, &[0x00, 0x03, 0xfd, 0xf0, 0x08, 0x34, 0x84, 0xdf]);
    /// RawCommand [100, -100] from 10, transfer ID 0, priority 8.
    const RAW_FRAME_TWO: (u32, &[u8]) = (0x0804_060a, &[0x64, 0x02, 0x73, 0xf0, 0xc0]);

    /// pydronecan's `base_crc` for each, which is the seed.
    #[test]
    fn signatures_give_the_seeds_pydronecan_has() {
        assert_eq!(NODE_STATUS.crc_seed(), 0xbe5f);
        assert_eq!(GET_NODE_INFO.crc_seed(), 0xd9a7);
        assert_eq!(ESC_RAW_COMMAND.crc_seed(), 0xe4b8);
    }

    fn response() -> NodeInfo {
        NodeInfo::new(
            NodeStatus {
                uptime_sec: 42,
                health: Health::Ok,
                mode: Mode::Operational,
                sub_mode: 0,
                vendor_specific_status_code: 0,
            },
            SoftwareVersion {
                major: 1,
                minor: 2,
                optional_field_flags: 1,
                vcs_commit: 0x0824_ddfe,
                image_crc: 0,
            },
            (3, 4),
            core::array::from_fn(|index| index as u8 + 1),
            "org.hermes.flight",
        )
        .unwrap()
    }

    fn status() -> NodeStatus {
        NodeStatus {
            uptime_sec: 12345,
            health: Health::Warning,
            mode: Mode::Maintenance,
            sub_mode: 3,
            vendor_specific_status_code: 0xbeef,
        }
    }

    fn all_frames(data_type: &DataType, transfer_id: u8, payload: &[u8]) -> std::vec::Vec<std::vec::Vec<u8>> {
        frames(data_type, transfer_id, payload)
            .map(|frame| frame.bytes().to_vec())
            .collect()
    }

    fn signature_of(header: &Header) -> Option<DataType> {
        match (header.kind, header.data_type) {
            (Kind::Message, 341) => Some(NODE_STATUS),
            (Kind::Message, 1030) => Some(ESC_RAW_COMMAND),
            (Kind::Request { .. } | Kind::Response { .. }, 1) => Some(GET_NODE_INFO),
            _ => None,
        }
    }

    #[test]
    fn identifiers_are_as_pydronecan_makes_them_and_come_apart_again() {
        let status = Header::message(16, 341, 10);
        assert_eq!(status.id(), Ok(NODE_STATUS_FRAME.0));
        assert_eq!(Header::from_id(NODE_STATUS_FRAME.0), status);
        let request = Header {
            priority: 30,
            data_type: 1,
            kind: Kind::Request { destination: 10 },
            source: 20,
        };
        assert_eq!(request.id(), Ok(REQUEST_FRAME.0));
        assert_eq!(Header::from_id(REQUEST_FRAME.0), request);
        let response = Header {
            priority: 30,
            data_type: 1,
            kind: Kind::Response { destination: 20 },
            source: 10,
        };
        assert_eq!(response.id(), Ok(RESPONSE_FRAMES[0].0));
        assert_eq!(Header::from_id(RESPONSE_FRAMES[0].0), response);
        assert_eq!(Header::message(8, 1030, 10).id(), Ok(RAW_FRAME.0));
    }

    #[test]
    fn anonymous_messages_carry_two_bits_of_type_and_a_discriminator() {
        let header = Header {
            priority: 30,
            data_type: 1,
            kind: Kind::Anonymous { discriminator: 0x1234 },
            source: 0,
        };
        let id = header.id().unwrap();
        assert_eq!(id, 30 << 24 | 0x1234 << 10 | 1 << 8);
        assert_eq!(Header::from_id(id), header);
        assert_eq!(Header { data_type: 4, ..header }.id(), Err(EncodeError::OutOfRange));
    }

    #[test]
    fn what_doesnt_fit_its_field_is_refused() {
        assert_eq!(Header::message(32, 341, 10).id(), Err(EncodeError::OutOfRange));
        assert_eq!(Header::message(16, 341, 0).id(), Err(EncodeError::OutOfRange));
        assert_eq!(Header::message(16, 341, 128).id(), Err(EncodeError::OutOfRange));
        let service = Header {
            priority: 0,
            data_type: 256,
            kind: Kind::Request { destination: 1 },
            source: 2,
        };
        assert_eq!(service.id(), Err(EncodeError::OutOfRange));
        let to_nobody = Header {
            data_type: 1,
            kind: Kind::Response { destination: 0 },
            ..service
        };
        assert_eq!(to_nobody.id(), Err(EncodeError::OutOfRange));
    }

    #[test]
    fn tail_bytes_go_both_ways() {
        for byte in 0..=255u8 {
            assert_eq!(Tail::from_byte(byte).byte(), byte);
        }
        let tail = Tail::from_byte(0xc7);
        assert!(tail.start && tail.end && !tail.toggle);
        assert_eq!(tail.transfer_id, 7);
    }

    #[test]
    fn node_status_encodes_as_pydronecan_does() {
        let payload = status().encode().unwrap();
        assert_eq!(all_frames(&NODE_STATUS, 7, &payload), [NODE_STATUS_FRAME.1.to_vec()]);
        assert_eq!(NodeStatus::decode(&payload), Some(status()));
        assert_eq!(NodeStatus::decode(&payload[..6]), None);
    }

    #[test]
    fn a_node_info_response_takes_nine_frames_as_pydronecan_makes_them() {
        let mut payload = [0; 160];
        let length = response().encode(&mut payload).unwrap();
        let expected: std::vec::Vec<_> = RESPONSE_FRAMES.iter().map(|(_, data)| data.to_vec()).collect();
        assert_eq!(all_frames(&GET_NODE_INFO, 3, &payload[..length]), expected);
        let decoded = NodeInfo::decode(&payload[..length]).unwrap();
        assert_eq!(decoded, response());
        assert_eq!(decoded.name(), b"org.hermes.flight");
    }

    #[test]
    fn raw_commands_are_fourteen_bits_each_as_pydronecan_packs_them() {
        let mut payload = [0; 40];
        let length = encode_raw_command(&[0, 8191, -8192, 1234], &mut payload).unwrap();
        assert_eq!(
            all_frames(&ESC_RAW_COMMAND, 31, &payload[..length]),
            [RAW_FRAME.1.to_vec()]
        );
        let length = encode_raw_command(&[100, -100], &mut payload).unwrap();
        assert_eq!(
            all_frames(&ESC_RAW_COMMAND, 0, &payload[..length]),
            [RAW_FRAME_TWO.1.to_vec()]
        );
        let (commands, count) = decode_raw_command(&RAW_FRAME.1[..7]).unwrap();
        assert_eq!(&commands[..count], &[0, 8191, -8192, 1234]);
        let (commands, count) = decode_raw_command(&RAW_FRAME_TWO.1[..4]).unwrap();
        assert_eq!(&commands[..count], &[100, -100]);
        assert_eq!(encode_raw_command(&[8192], &mut payload), Err(EncodeError::OutOfRange));
        assert_eq!(encode_raw_command(&[-8193], &mut payload), Err(EncodeError::OutOfRange));
        assert_eq!(encode_raw_command(&[0; 21], &mut payload), Err(EncodeError::TooLong));
    }

    #[test]
    fn twenty_escs_take_several_frames_and_come_back() {
        let commands: [i16; 20] = core::array::from_fn(|index| (index as i16 - 10) * 800);
        let mut payload = [0; 40];
        let length = encode_raw_command(&commands, &mut payload).unwrap();
        assert_eq!(length, 35);
        let mut receiver = Receiver::<2, 64>::new(20, TRANSFER_TIMEOUT_MS);
        let id = Header::message(8, 1030, 10).id().unwrap();
        let mut got = None;
        for frame in frames(&ESC_RAW_COMMAND, 4, &payload[..length]) {
            if let Some(transfer) = receiver.accept(id, frame.bytes(), 0, signature_of).unwrap() {
                got = decode_raw_command(transfer.payload);
            }
        }
        let (decoded, count) = got.unwrap();
        assert_eq!(&decoded[..count], &commands);
    }

    fn receive_all<const S: usize, const N: usize>(
        receiver: &mut Receiver<S, N>,
        frames: &[(u32, &[u8])],
        now_ms: u64,
    ) -> Result<Option<std::vec::Vec<u8>>, RxError> {
        let mut out = None;
        for (id, data) in frames {
            if let Some(transfer) = receiver.accept(*id, data, now_ms, signature_of)? {
                out = Some(transfer.payload.to_vec());
            }
        }
        Ok(out)
    }

    #[test]
    fn pydronecans_frames_come_back_together() {
        let mut receiver = Receiver::<4, 160>::new(20, TRANSFER_TIMEOUT_MS);
        let payload = receive_all(&mut receiver, &RESPONSE_FRAMES, 5).unwrap().unwrap();
        assert_eq!(NodeInfo::decode(&payload), Some(response()));
        assert_eq!(receiver.in_progress(), 0);
        let payload = receive_all(&mut receiver, &[NODE_STATUS_FRAME], 5).unwrap().unwrap();
        assert_eq!(NodeStatus::decode(&payload), Some(status()));
    }

    #[test]
    fn a_service_for_another_node_is_none_of_its_business() {
        let mut receiver = Receiver::<4, 160>::new(21, TRANSFER_TIMEOUT_MS);
        assert_eq!(receive_all(&mut receiver, &RESPONSE_FRAMES, 0), Ok(None));
        assert_eq!(receiver.in_progress(), 0);
        let mut receiver = Receiver::<4, 160>::new(10, TRANSFER_TIMEOUT_MS);
        assert_eq!(
            receive_all(&mut receiver, &[REQUEST_FRAME], 0),
            Ok(Some(std::vec::Vec::new()))
        );
    }

    #[test]
    fn what_the_node_hasnt_asked_for_is_ignored() {
        let mut receiver = Receiver::<4, 160>::new(20, TRANSFER_TIMEOUT_MS);
        let other = Header::message(16, 342, 10).id().unwrap();
        assert_eq!(receiver.accept(other, &[0xc0], 0, signature_of), Ok(None));
    }

    /// The response's frames with something done to one of them.
    fn damaged(index: usize, change: impl Fn(&mut std::vec::Vec<u8>)) -> std::vec::Vec<(u32, std::vec::Vec<u8>)> {
        RESPONSE_FRAMES
            .iter()
            .enumerate()
            .map(|(at, (id, data))| {
                let mut data = data.to_vec();
                if at == index {
                    change(&mut data);
                }
                (*id, data)
            })
            .collect()
    }

    fn feed(receiver: &mut Receiver<4, 160>, frames: &[(u32, std::vec::Vec<u8>)]) -> std::vec::Vec<RxError> {
        let mut errors = std::vec::Vec::new();
        for (id, data) in frames {
            if let Err(error) = receiver.accept(*id, data, 0, signature_of) {
                errors.push(error);
            }
        }
        errors
    }

    #[test]
    fn a_wrong_byte_anywhere_fails_the_crc() {
        for index in 0..RESPONSE_FRAMES.len() {
            let mut receiver = Receiver::<4, 160>::new(20, TRANSFER_TIMEOUT_MS);
            let frames = damaged(index, |data| data[0] ^= 0x10);
            assert_eq!(feed(&mut receiver, &frames), [RxError::Crc], "frame {index}");
        }
    }

    #[test]
    fn the_signature_is_in_the_crc_so_a_type_that_differs_is_caught() {
        let mut receiver = Receiver::<4, 160>::new(20, TRANSFER_TIMEOUT_MS);
        let wrong = |_: &Header| {
            Some(DataType {
                id: 1,
                signature: GET_NODE_INFO.signature ^ 1,
            })
        };
        let mut errors = std::vec::Vec::new();
        for (id, data) in RESPONSE_FRAMES {
            if let Err(error) = receiver.accept(id, data, 0, wrong) {
                errors.push(error);
            }
        }
        assert_eq!(errors, [RxError::Crc]);
    }

    #[test]
    fn a_toggle_the_same_twice_is_refused_and_the_transfer_forgotten() {
        let mut receiver = Receiver::<4, 160>::new(20, TRANSFER_TIMEOUT_MS);
        let frames = damaged(4, |data| *data.last_mut().unwrap() ^= 0x20);
        // The rest have nothing to belong to.
        let errors = feed(&mut receiver, &frames);
        assert_eq!(errors[0], RxError::Toggle);
        assert!(errors[1..].iter().all(|error| *error == RxError::NotStarted));
        assert_eq!(errors.len(), 5);
        // A single frame with its toggle set isn't one either.
        let mut single = NODE_STATUS_FRAME.1.to_vec();
        *single.last_mut().unwrap() |= 0x20;
        assert_eq!(
            receiver.accept(NODE_STATUS_FRAME.0, &single, 0, signature_of),
            Err(RxError::Toggle)
        );
    }

    #[test]
    fn a_frame_of_another_transfer_in_the_middle_is_refused() {
        let mut receiver = Receiver::<4, 160>::new(20, TRANSFER_TIMEOUT_MS);
        let frames = damaged(3, |data| *data.last_mut().unwrap() ^= 0x01);
        let errors = feed(&mut receiver, &frames);
        assert_eq!(errors[0], RxError::TransferId);
        assert_eq!(errors.len(), 6);
    }

    #[test]
    fn frames_without_a_start_belong_to_nothing() {
        let mut receiver = Receiver::<4, 160>::new(20, TRANSFER_TIMEOUT_MS);
        let frames = damaged(0, |data| *data.last_mut().unwrap() &= !0x80);
        let errors = feed(&mut receiver, &frames);
        assert_eq!(errors.len(), 9);
        assert!(errors.iter().all(|error| *error == RxError::NotStarted));
    }

    #[test]
    fn without_an_end_nothing_is_finished() {
        let mut receiver = Receiver::<4, 160>::new(20, TRANSFER_TIMEOUT_MS);
        let frames = damaged(8, |data| *data.last_mut().unwrap() &= !0x40);
        assert!(feed(&mut receiver, &frames).is_empty());
        assert_eq!(receiver.in_progress(), 1);
        // And an end early is a short payload, whose CRC is wrong.
        let mut receiver = Receiver::<4, 160>::new(20, TRANSFER_TIMEOUT_MS);
        let frames = damaged(5, |data| *data.last_mut().unwrap() |= 0x40);
        assert_eq!(feed(&mut receiver, &frames[..6]), [RxError::Crc]);
    }

    #[test]
    fn a_transfer_that_takes_too_long_is_given_up() {
        let mut receiver = Receiver::<4, 160>::new(20, TRANSFER_TIMEOUT_MS);
        for (id, data) in &RESPONSE_FRAMES[..4] {
            assert_eq!(receiver.accept(*id, data, 100, signature_of), Ok(None));
        }
        let (id, data) = RESPONSE_FRAMES[4];
        assert_eq!(
            receiver.accept(id, data, 100 + TRANSFER_TIMEOUT_MS + 1, signature_of),
            Err(RxError::TimedOut)
        );
        // And it's forgotten.
        let (id, data) = RESPONSE_FRAMES[5];
        assert_eq!(
            receiver.accept(id, data, 100 + TRANSFER_TIMEOUT_MS + 2, signature_of),
            Err(RxError::NotStarted)
        );
        // Just in time is fine.
        let mut receiver = Receiver::<4, 160>::new(20, TRANSFER_TIMEOUT_MS);
        let mut last = None;
        for (index, (id, data)) in RESPONSE_FRAMES.iter().enumerate() {
            let now = if index == 0 { 100 } else { 100 + TRANSFER_TIMEOUT_MS };
            last = receiver
                .accept(*id, data, now, signature_of)
                .unwrap()
                .map(|t| t.payload.len());
        }
        assert!(last.is_some());
    }

    #[test]
    fn a_new_start_from_the_same_sender_replaces_what_it_had_going() {
        let mut receiver = Receiver::<4, 160>::new(20, TRANSFER_TIMEOUT_MS);
        for (id, data) in &RESPONSE_FRAMES[..3] {
            receiver.accept(*id, data, 0, signature_of).unwrap();
        }
        let payload = receive_all(&mut receiver, &RESPONSE_FRAMES, 0).unwrap().unwrap();
        assert_eq!(NodeInfo::decode(&payload), Some(response()));
    }

    #[test]
    fn senders_are_kept_apart_and_slots_run_out() {
        let mut receiver = Receiver::<1, 160>::new(20, TRANSFER_TIMEOUT_MS);
        receiver
            .accept(RESPONSE_FRAMES[0].0, RESPONSE_FRAMES[0].1, 0, signature_of)
            .unwrap();
        // Another sender's first frame, from node 11.
        let other = RESPONSE_FRAMES[0].0 + 1;
        assert_eq!(
            receiver.accept(other, RESPONSE_FRAMES[0].1, 0, signature_of),
            Err(RxError::NoSlot)
        );
        // Once the first has timed out its slot's free.
        assert_eq!(
            receiver.accept(other, RESPONSE_FRAMES[0].1, TRANSFER_TIMEOUT_MS + 1, signature_of),
            Ok(None)
        );
    }

    #[test]
    fn what_doesnt_fit_the_buffer_is_refused() {
        let mut receiver = Receiver::<4, 16>::new(20, TRANSFER_TIMEOUT_MS);
        let errors: std::vec::Vec<_> = RESPONSE_FRAMES
            .iter()
            .filter_map(|(id, data)| receiver.accept(*id, data, 0, signature_of).err())
            .collect();
        assert_eq!(errors[0], RxError::TooLong);
        assert_eq!(
            receiver.accept(1 << 8 | 10, &[], 0, |_| Some(NODE_STATUS)),
            Err(RxError::Malformed)
        );
    }

    #[test]
    fn bits_go_both_ways_at_every_width() {
        let mut state = 0x1234_5678_9abc_def0u64;
        for _ in 0..2000 {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            let mut out = [0; 32];
            let mut writer = BitWriter::new(&mut out);
            let mut written = std::vec::Vec::new();
            let mut seed = state;
            while writer.len() < 24 {
                let bits = (seed % 64 + 1) as u32;
                seed = seed.rotate_left(7) ^ 0x9e37_79b9;
                let value = if bits == 64 { seed } else { seed & ((1 << bits) - 1) };
                writer.unsigned(value, bits).unwrap();
                written.push((value, bits));
            }
            let mut reader = BitReader::new(&out);
            for (value, bits) in written {
                assert_eq!(reader.unsigned(bits), Some(value));
            }
        }
        let mut out = [0; 2];
        let mut writer = BitWriter::new(&mut out);
        writer.signed(-3, 5).unwrap();
        assert_eq!(writer.unsigned(4, 2), Err(EncodeError::OutOfRange));
        assert_eq!(writer.unsigned(0, 12), Err(EncodeError::TooLong));
        assert_eq!(writer.signed(16, 5), Err(EncodeError::OutOfRange));
        assert_eq!(BitReader::new(&out).signed(5), Some(-3));
    }
}
