//! CDC's network control model, as Zephyr's `usbd_cdc_ncm`: an Ethernet link to the host whose bulk
//! transfers are NCM transfer blocks, each of which carries several frames. The interfaces are ECM's
//! ([`super::cdc_ecm`]), with NCM's subclass and functional descriptor, and the data interface's protocol
//! saying its transfers are NTBs.
//!
//! **NTB16.** A block starts with its header, NTH16: "NCMH", its own length (12), a sequence number, the
//! block's length and where its first datagram pointer table is. An NDP16 is "NCM0", its length, where the
//! next is, and pairs of a datagram's index and length, ended by a pair of zeros. NTB32 isn't offered.
//!
//! **From the host.** A block ends at a short packet, or when it's as long as `dwNtbOutMaxSize`, which Linux
//! pads its blocks to. Everything in it is checked before it's believed, as the host wrote it: the header's
//! signature, length and block length, which can't be more than came; each table's place, which has to be on
//! a 4-byte boundary and inside the block, signature, and length, at least 16 and a multiple of 4; each
//! datagram's, inside the block and no longer than a frame; tables chained by their next index, at most
//! [`MAX_TABLES`], so a chain that loops ends. A table's pairs are read up to its zero pair or its end,
//! whichever is first, and at most `wNtbOutMaxDatagrams` of them. A block whose header or first table is no
//! good is dropped whole; a datagram that's no good is passed over and the rest are taken. A block's
//! datagrams are handed on one at a time, and the next block NAKed until they've all been taken.
//!
//! **To the host.** Frames are put in a block one after another, each on a 4-byte boundary, until the next
//! wouldn't fit in what the host asked for with SET_NTB_INPUT_SIZE (no less than 2048 bytes, as NCM's 3.2.1
//! says it can't be, and no more than this side's own), or there are [`MAX_SEND_DATAGRAMS`] of them. When the
//! host asks for one, the block's table is written after its last datagram and the block sent; frames that
//! come meanwhile go in the next block. A block of whole packets that's shorter than the host's maximum is
//! followed by a zero-length packet.

use super::cdc_ecm::{
    CLASS_CDC, CLASS_CDC_DATA, CS_INTERFACE, Counts, ENDPOINTS, HEADER, MAX_FRAME, Notifications,
    SET_ETHERNET_PACKET_FILTER, UNION, bulk_packet, ethernet_descriptor, mac_text,
};
use super::{Class, EndpointSpec, In, Out, Setup, Speed, Stall, Writer};
use crate::usb::request_type::{CLASS, INTERFACE};

pub use super::cdc_ecm::{DATA_IN, DATA_OUT, NOTIFY};

pub const SUBCLASS_NCM: u8 = 0x0d;
/// The data interface's protocol: its transfers are NTBs.
pub const PROTOCOL_NTB: u8 = 0x01;
pub const NCM_FUNCTIONAL: u8 = 0x1a;

pub const GET_NTB_PARAMETERS: u8 = 0x80;
pub const GET_NTB_FORMAT: u8 = 0x83;
pub const SET_NTB_FORMAT: u8 = 0x84;
pub const GET_NTB_INPUT_SIZE: u8 = 0x85;
pub const SET_NTB_INPUT_SIZE: u8 = 0x86;

/// bmNetworkCapabilities: SET_ETHERNET_PACKET_FILTER, and nothing else.
pub const CAPABILITIES: u8 = 0x01;
/// bmNtbFormatsSupported: NTB16 only.
const FORMATS: u16 = 0x0001;

pub const NTH16_SIGNATURE: u32 = 0x484d_434e;
pub const NDP16_SIGNATURE: u32 = 0x304d_434e;
pub const NTH16_LENGTH: usize = 12;
/// An NDP16 with one datagram and its zero pair, the least there can be.
pub const NDP16_MIN_LENGTH: usize = 16;
/// The least a host can ask an NTB to the host to be: NCM 1.0's 3.2.1.
pub const MIN_NTB_IN: u32 = 2048;
/// What frames and tables are put on.
pub const ALIGNMENT: usize = 4;
/// The most tables followed in one block.
pub const MAX_TABLES: usize = 4;
/// The most frames put in one block to the host.
pub const MAX_SEND_DATAGRAMS: usize = 16;

fn read_u16(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes([*bytes.get(at)?, *bytes.get(at + 1)?]))
}

fn read_u32(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes([
        *bytes.get(at)?,
        *bytes.get(at + 1)?,
        *bytes.get(at + 2)?,
        *bytes.get(at + 3)?,
    ]))
}

const fn align(at: usize) -> usize {
    (at + ALIGNMENT - 1) & !(ALIGNMENT - 1)
}

/// Why an NTB from the host was no good.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum NtbError {
    /// Not "NCMH", or a header length other than 12.
    Header,
    /// A block length shorter than its header or longer than came.
    BlockLength,
    /// A table not on a 4-byte boundary, or not inside the block.
    TableIndex,
    /// Not "NCM0", or a length that's too short, not a multiple of 4, or past the block.
    Table,
}

/// Where the datagrams of a checked NTB16 are: what's left of the table now being read, and the tables after.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Reader {
    block: usize,
    table: usize,
    table_end: usize,
    entry: usize,
    tables: usize,
    taken: usize,
    max_datagrams: usize,
}

impl Reader {
    /// Checks an NTB16's header and first table: `received` is how much came, of which the block is what its
    /// header says. `max_datagrams` is at most how many are taken from it, 0 for no limit.
    pub fn new(ntb: &[u8], max_datagrams: usize) -> Result<Self, NtbError> {
        if read_u32(ntb, 0) != Some(NTH16_SIGNATURE) || read_u16(ntb, 4) != Some(NTH16_LENGTH as u16) {
            return Err(NtbError::Header);
        }
        let block = usize::from(read_u16(ntb, 8).ok_or(NtbError::Header)?);
        if block < NTH16_LENGTH + NDP16_MIN_LENGTH || block > ntb.len() {
            return Err(NtbError::BlockLength);
        }
        let first = usize::from(read_u16(ntb, 10).ok_or(NtbError::Header)?);
        let mut reader = Self {
            block,
            table: 0,
            table_end: 0,
            entry: 0,
            tables: 0,
            taken: 0,
            max_datagrams: if max_datagrams == 0 { usize::MAX } else { max_datagrams },
        };
        reader.open_table(ntb, first)?;
        Ok(reader)
    }

    fn open_table(&mut self, ntb: &[u8], at: usize) -> Result<(), NtbError> {
        if at < NTH16_LENGTH || !at.is_multiple_of(ALIGNMENT) || at + 8 > self.block {
            return Err(NtbError::TableIndex);
        }
        let length = usize::from(read_u16(ntb, at + 4).ok_or(NtbError::Table)?);
        if read_u32(ntb, at) != Some(NDP16_SIGNATURE)
            || length < NDP16_MIN_LENGTH
            || !length.is_multiple_of(ALIGNMENT)
            || at + length > self.block
        {
            return Err(NtbError::Table);
        }
        self.table = at;
        self.table_end = at + length;
        self.entry = at + 8;
        self.tables += 1;
        Ok(())
    }

    /// The next datagram, as where it is in the block and how long it is: `Some(Err(()))` for one that's no
    /// good, passed over; `None` once there are no more.
    pub fn next(&mut self, ntb: &[u8]) -> Option<Result<(usize, usize), ()>> {
        loop {
            if self.taken >= self.max_datagrams || self.table == 0 {
                return None;
            }
            if self.entry + 4 <= self.table_end {
                let index = usize::from(read_u16(ntb, self.entry)?);
                let length = usize::from(read_u16(ntb, self.entry + 2)?);
                if index != 0 && length != 0 {
                    self.entry += 4;
                    self.taken += 1;
                    if index < NTH16_LENGTH || index + length > self.block || length > MAX_FRAME {
                        return Some(Err(()));
                    }
                    return Some(Ok((index, length)));
                }
            }
            // This table's done, at its zero pair or its end: on to the next, if there is one.
            let next = usize::from(read_u16(ntb, self.table + 6)?);
            self.table = 0;
            if next == 0 || self.tables >= MAX_TABLES || self.open_table(ntb, next).is_err() {
                return None;
            }
        }
    }
}

/// An NTB16 being made, `SIZE` bytes at most: frames, then the table that says where they are.
pub struct Writer16<const SIZE: usize> {
    bytes: [u8; SIZE],
    end: usize,
    datagrams: [(u16, u16); MAX_SEND_DATAGRAMS],
    count: usize,
}

impl<const SIZE: usize> Default for Writer16<SIZE> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const SIZE: usize> Writer16<SIZE> {
    pub const fn new() -> Self {
        Self {
            bytes: [0; SIZE],
            end: NTH16_LENGTH,
            datagrams: [(0, 0); MAX_SEND_DATAGRAMS],
            count: 0,
        }
    }

    pub fn clear(&mut self) {
        self.end = NTH16_LENGTH;
        self.count = 0;
    }

    pub fn count(&self) -> usize {
        self.count
    }

    fn table_length(count: usize) -> usize {
        8 + 4 * (count + 1)
    }

    /// The longest frame that would still fit in a block of `limit` bytes with its table.
    pub fn room(&self, limit: usize) -> usize {
        let limit = limit.min(SIZE);
        let at = align(self.end);
        limit.saturating_sub(at + Self::table_length(self.count + 1) + ALIGNMENT - 1)
    }

    /// Adds a frame, if it fits in a block of `limit` bytes with its table.
    pub fn add(&mut self, frame: &[u8], limit: usize) -> bool {
        let limit = limit.min(SIZE);
        let at = align(self.end);
        if self.count == MAX_SEND_DATAGRAMS
            || frame.is_empty()
            || frame.len() > MAX_FRAME
            || align(at + frame.len()) + Self::table_length(self.count + 1) > limit
        {
            return false;
        }
        self.bytes[self.end..at].fill(0);
        self.bytes[at..at + frame.len()].copy_from_slice(frame);
        self.datagrams[self.count] = (at as u16, frame.len() as u16);
        self.count += 1;
        self.end = at + frame.len();
        true
    }

    /// Writes the header and the table, and says how long the block is.
    pub fn finish(&mut self, sequence: u16) -> usize {
        let table = align(self.end);
        self.bytes[self.end..table].fill(0);
        let table_length = Self::table_length(self.count);
        let block = table + table_length;
        self.bytes[..4].copy_from_slice(&NTH16_SIGNATURE.to_le_bytes());
        self.bytes[4..6].copy_from_slice(&(NTH16_LENGTH as u16).to_le_bytes());
        self.bytes[6..8].copy_from_slice(&sequence.to_le_bytes());
        self.bytes[8..10].copy_from_slice(&(block as u16).to_le_bytes());
        self.bytes[10..12].copy_from_slice(&(table as u16).to_le_bytes());
        self.bytes[table..table + 4].copy_from_slice(&NDP16_SIGNATURE.to_le_bytes());
        self.bytes[table + 4..table + 6].copy_from_slice(&(table_length as u16).to_le_bytes());
        self.bytes[table + 6..table + 8].fill(0);
        let mut entry = table + 8;
        for &(index, length) in &self.datagrams[..self.count] {
            self.bytes[entry..entry + 2].copy_from_slice(&index.to_le_bytes());
            self.bytes[entry + 2..entry + 4].copy_from_slice(&length.to_le_bytes());
            entry += 4;
        }
        self.bytes[entry..entry + 4].fill(0);
        block
    }

    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }
}

/// What NCM has counted, beyond what any link does.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct NcmCounts {
    pub link: Counts,
    /// Blocks from the host, and those of them with more than one frame.
    pub blocks_received: u32,
    pub multiple_received: u32,
    /// Blocks to the host, and those with more than one.
    pub blocks_sent: u32,
    pub multiple_sent: u32,
    /// Blocks from the host dropped whole, and datagrams in good ones passed over.
    pub bad_blocks: u32,
    pub bad_datagrams: u32,
}

/// CDC NCM: blocks of up to `OUT` bytes from the host and `IN` to it, and `MAX_DATAGRAMS` frames read from
/// one block from the host (`wNtbOutMaxDatagrams`; 0 for no limit).
pub struct CdcNcm<const OUT: usize, const IN: usize, const MAX_DATAGRAMS: usize> {
    host_mac: [u8; 12],
    packet: usize,
    speed: Speed,
    first_interface: u8,
    configured: bool,
    data_on: bool,
    carrier: bool,
    filter: u16,
    notifications: Notifications,
    /// What the host's asked blocks to it to be at most.
    in_limit: usize,
    /// The block from the host now coming in, or being read.
    rx: [u8; OUT],
    receiving: usize,
    too_long: bool,
    reader: Option<Reader>,
    /// The block being filled, and the one being sent, which is `sending` bytes long and `sent` of them gone.
    tx: [Writer16<IN>; 2],
    filling: usize,
    sending: Option<usize>,
    sent: usize,
    owed_short: bool,
    sequence: u16,
    counts: NcmCounts,
}

impl<const OUT: usize, const IN: usize, const MAX_DATAGRAMS: usize> CdcNcm<OUT, IN, MAX_DATAGRAMS> {
    const SIZES_ARE_NCM_S: () = assert!(OUT >= MIN_NTB_IN as usize && IN >= MIN_NTB_IN as usize && IN <= 65535);

    pub const fn new(host_mac: [u8; 6]) -> Self {
        let () = Self::SIZES_ARE_NCM_S;
        Self {
            host_mac: mac_text(host_mac),
            packet: 64,
            speed: Speed::Full,
            first_interface: 0,
            configured: false,
            data_on: false,
            carrier: true,
            filter: 0,
            notifications: Notifications::new(),
            in_limit: IN,
            rx: [0; OUT],
            receiving: 0,
            too_long: false,
            reader: None,
            tx: [Writer16::new(), Writer16::new()],
            filling: 0,
            sending: None,
            sent: 0,
            owed_short: false,
            sequence: 0,
            counts: NcmCounts {
                link: Counts {
                    received: 0,
                    sent: 0,
                    dropped: 0,
                    padding_removed: 0,
                },
                blocks_received: 0,
                multiple_received: 0,
                blocks_sent: 0,
                multiple_sent: 0,
                bad_blocks: 0,
                bad_datagrams: 0,
            },
        }
    }

    pub fn is_up(&self) -> bool {
        self.configured && self.data_on
    }

    pub fn set_carrier(&mut self, up: bool) {
        if self.carrier != up && self.is_up() {
            self.notifications.link(up);
        }
        self.carrier = up;
    }

    pub fn packet_filter(&self) -> u16 {
        self.filter
    }

    /// What the host last asked blocks to it to be at most.
    pub fn in_limit(&self) -> usize {
        self.in_limit
    }

    pub fn counts(&self) -> NcmCounts {
        self.counts
    }

    /// How many frames are in the block being filled, not yet sent.
    pub fn unsent(&self) -> usize {
        self.tx[self.filling].count()
    }

    /// Whether the block being filled has room for another frame as long as Ethernet's longest.
    pub fn has_room_for_more(&self) -> bool {
        let block = &self.tx[self.filling];
        block.count() < MAX_SEND_DATAGRAMS && block.room(self.in_limit) >= MAX_FRAME
    }

    /// Puts a frame in the block now being filled; `false` if it's full, or the link isn't up.
    pub fn send(&mut self, frame: &[u8]) -> bool {
        if !self.is_up() || !self.carrier {
            return false;
        }
        let limit = self.in_limit;
        self.tx[self.filling].add(frame, limit)
    }

    /// Takes the next frame from the host into `out`, saying how long it was; a frame longer than `out` is
    /// lost. Once the last good one in a block is taken, the next block can come.
    pub fn receive(&mut self, out: &mut [u8]) -> Option<usize> {
        let reader = self.reader.as_mut()?;
        let block = &self.rx[..self.receiving];
        let taken = loop {
            match reader.next(block) {
                Some(Ok((index, length))) => {
                    self.counts.link.received += 1;
                    if length > out.len() {
                        self.counts.link.dropped += 1;
                        break 0;
                    }
                    out[..length].copy_from_slice(&block[index..index + length]);
                    break length;
                }
                Some(Err(())) => self.counts.bad_datagrams += 1,
                None => {
                    self.reader = None;
                    self.receiving = 0;
                    return None;
                }
            }
        };
        // Done with the block as soon as there's nothing good left in it, so that the next can come.
        let mut look = *reader;
        let mut bad = 0;
        loop {
            match look.next(block) {
                Some(Ok(_)) => break,
                Some(Err(())) => bad += 1,
                None => {
                    self.counts.bad_datagrams += bad;
                    self.reader = None;
                    self.receiving = 0;
                    break;
                }
            }
        }
        Some(taken)
    }

    /// Whether a block from the host is waiting to be read.
    pub fn has_received(&self) -> bool {
        self.reader.is_some()
    }

    fn reset_data(&mut self) {
        self.receiving = 0;
        self.too_long = false;
        self.reader = None;
        for block in &mut self.tx {
            block.clear();
        }
        self.filling = 0;
        self.sending = None;
        self.sent = 0;
        self.owed_short = false;
        self.sequence = 0;
        self.notifications.clear();
    }

    /// A block from the host has all come.
    fn block_done(&mut self) {
        let length = self.receiving;
        if self.too_long || length == 0 {
            self.counts.bad_blocks += u32::from(self.too_long);
            self.receiving = 0;
            self.too_long = false;
            return;
        }
        self.counts.blocks_received += 1;
        match Reader::new(&self.rx[..length], MAX_DATAGRAMS) {
            Ok(reader) => {
                // Counted by how many pairs are there, good or not.
                let mut look = reader;
                let mut count = 0;
                while look.next(&self.rx[..length]).is_some() {
                    count += 1;
                }
                if count > 1 {
                    self.counts.multiple_received += 1;
                }
                self.reader = Some(reader);
            }
            Err(_) => {
                self.counts.bad_blocks += 1;
                self.receiving = 0;
            }
        }
    }
}

impl<const OUT: usize, const IN: usize, const MAX_DATAGRAMS: usize> Class for CdcNcm<OUT, IN, MAX_DATAGRAMS> {
    fn interfaces(&self) -> u8 {
        2
    }

    fn endpoints(&self) -> &[EndpointSpec] {
        &ENDPOINTS
    }

    fn bound(&mut self, first_interface: u8) {
        self.first_interface = first_interface;
    }

    fn at_speed(&mut self, speed: Speed) {
        self.speed = speed;
        self.packet = bulk_packet(speed);
    }

    fn descriptors(&self, out: &mut Writer<'_>) {
        let control = out.interface_number(0);
        let data = out.interface_number(1);
        out.association(0, 2, (CLASS_CDC, SUBCLASS_NCM, 0));
        out.interface(0, 0, 1, (CLASS_CDC, SUBCLASS_NCM, 0), 0);
        out.raw(&[5, CS_INTERFACE, HEADER, 0x10, 0x01]);
        out.raw(&[5, CS_INTERFACE, UNION, control, data]);
        out.raw(&ethernet_descriptor(out.string(0)));
        // NCM 1.0.
        out.raw(&[6, CS_INTERFACE, NCM_FUNCTIONAL, 0x00, 0x01, CAPABILITIES]);
        out.endpoint(NOTIFY);
        out.interface(1, 0, 0, (CLASS_CDC_DATA, 0, PROTOCOL_NTB), 0);
        out.interface(1, 1, 2, (CLASS_CDC_DATA, 0, PROTOCOL_NTB), 0);
        out.endpoint(DATA_IN);
        out.endpoint(DATA_OUT);
    }

    fn alternates(&self, interface: u8) -> u8 {
        if interface == 1 { 2 } else { 1 }
    }

    fn configured(&mut self, on: bool) {
        self.configured = on;
        self.data_on = false;
        self.filter = 0;
        self.in_limit = IN;
        self.reset_data();
    }

    fn set_alternate(&mut self, interface: u8, alternate: u8) {
        if interface != 1 {
            return;
        }
        // NCM 1.0's 7.2: setting 0 resets the function, its NTB input size and format among it; setting 1
        // keeps what the host set while in setting 0, as Linux sets the size before it chooses setting 1.
        self.reset_data();
        if alternate == 0 {
            self.in_limit = IN;
        }
        self.data_on = alternate == 1;
        if self.data_on && self.carrier {
            self.notifications.link(true);
        }
    }

    fn control(&mut self, setup: &Setup, data: &[u8], reply: &mut [u8]) -> Result<usize, Stall> {
        if setup.request_type & 0x60 != CLASS || setup.request_type & 0x1f != INTERFACE || setup.index & 0xff != 0 {
            return Err(Stall);
        }
        let length = usize::from(setup.length);
        match (setup.request, setup.is_in()) {
            (GET_NTB_PARAMETERS, true) => {
                let mut parameters = [0u8; 28];
                parameters[0..2].copy_from_slice(&28u16.to_le_bytes());
                parameters[2..4].copy_from_slice(&FORMATS.to_le_bytes());
                parameters[4..8].copy_from_slice(&(IN as u32).to_le_bytes());
                // wNdpInDivisor, wNdpInPayloadRemainder, wNdpInAlignment.
                parameters[8..10].copy_from_slice(&(ALIGNMENT as u16).to_le_bytes());
                parameters[12..14].copy_from_slice(&(ALIGNMENT as u16).to_le_bytes());
                parameters[16..20].copy_from_slice(&(OUT as u32).to_le_bytes());
                parameters[20..22].copy_from_slice(&(ALIGNMENT as u16).to_le_bytes());
                parameters[24..26].copy_from_slice(&(ALIGNMENT as u16).to_le_bytes());
                parameters[26..28].copy_from_slice(&(MAX_DATAGRAMS as u16).to_le_bytes());
                let length = length.min(parameters.len()).min(reply.len());
                reply[..length].copy_from_slice(&parameters[..length]);
                Ok(length)
            }
            (GET_NTB_INPUT_SIZE, true) => {
                let size = (self.in_limit as u32).to_le_bytes();
                let length = length.min(4).min(reply.len());
                reply[..length].copy_from_slice(&size[..length]);
                Ok(length)
            }
            // The 4-byte form only: the 8-byte one, with a count, isn't in bmNetworkCapabilities.
            (SET_NTB_INPUT_SIZE, false) if length == 4 && data.len() == 4 => {
                let size = u32::from_le_bytes([data[0], data[1], data[2], data[3]]);
                if !(MIN_NTB_IN..=IN as u32).contains(&size) {
                    return Err(Stall);
                }
                self.in_limit = size as usize;
                Ok(0)
            }
            (GET_NTB_FORMAT, true) => {
                let length = length.min(2).min(reply.len());
                reply[..length].fill(0);
                Ok(length)
            }
            (SET_NTB_FORMAT, false) if length == 0 && setup.value == 0 => Ok(0),
            (SET_ETHERNET_PACKET_FILTER, false) if length == 0 && data.is_empty() => {
                self.filter = setup.value;
                Ok(0)
            }
            _ => Err(Stall),
        }
    }

    fn in_packet(&mut self, endpoint: usize, buffer: &mut [u8]) -> In {
        match endpoint {
            NOTIFY if self.configured => {
                let interface = self.first_interface;
                self.notifications.next(interface, self.speed, buffer)
            }
            DATA_IN if self.is_up() => {
                if self.owed_short {
                    self.owed_short = false;
                    return In::Packet(0);
                }
                if self.sending.is_none() {
                    let block = &mut self.tx[self.filling];
                    if block.count() == 0 {
                        return In::Nak;
                    }
                    let count = block.count();
                    let length = block.finish(self.sequence);
                    self.sequence = self.sequence.wrapping_add(1);
                    self.counts.blocks_sent += 1;
                    self.counts.link.sent += count as u32;
                    if count > 1 {
                        self.counts.multiple_sent += 1;
                    }
                    self.sending = Some(length);
                    self.sent = 0;
                    self.filling ^= 1;
                    self.tx[self.filling].clear();
                }
                let Some(length) = self.sending else {
                    return In::Nak;
                };
                let block = &self.tx[self.filling ^ 1];
                let chunk = (length - self.sent).min(buffer.len());
                buffer[..chunk].copy_from_slice(&block.bytes()[self.sent..self.sent + chunk]);
                self.sent += chunk;
                if self.sent == length {
                    // A block that fills the host's transfer ends it; a shorter one of whole packets needs a
                    // zero-length packet.
                    self.owed_short = chunk == buffer.len() && length < self.in_limit;
                    self.sending = None;
                    self.tx[self.filling ^ 1].clear();
                }
                In::Packet(chunk)
            }
            _ => In::Nak,
        }
    }

    fn out_packet(&mut self, endpoint: usize, data: &[u8]) -> Out {
        if endpoint != DATA_OUT {
            return Out::Stall;
        }
        if !self.is_up() || self.reader.is_some() {
            // The block before is still being read.
            return Out::Nak;
        }
        if !self.too_long {
            if self.receiving + data.len() <= OUT {
                self.rx[self.receiving..self.receiving + data.len()].copy_from_slice(data);
                self.receiving += data.len();
            } else {
                self.too_long = true;
            }
        }
        if data.len() < self.packet || (!self.too_long && self.receiving == OUT) {
            self.block_done();
        }
        Out::Ack
    }

    fn string(&self, index: u8) -> Option<&str> {
        match index {
            0 => core::str::from_utf8(&self.host_mac).ok(),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests;
