//! Mass storage, as Zephyr's `usbd_msc`: Bulk-Only Transport, with SCSI's block commands on one logical
//! unit of 512-byte blocks.
//!
//! A command is a 31-byte CBW on the OUT endpoint, then its data either way, then a 13-byte CSW on the IN
//! endpoint. What the host said it expects and what the command means to move can differ, and section 6.7
//! of the transport's specification says what's done in each of its thirteen cases: the data that both
//! agree on is moved, a halt stops what the device won't move, the CSW's residue says what wasn't, and a
//! phase error where the two can't be reconciled. A CBW that isn't valid and meaningful halts both
//! endpoints until the host's reset recovery, however often their halts are cleared.

use super::{Class, EndpointSpec, In, Out, Setup, Stall, Writer};
use crate::usb::request_type::{CLASS, IN as TO_HOST};

pub const BLOCK: usize = 512;

pub const BULK_ONLY_RESET: u8 = 0xff;
pub const GET_MAX_LUN: u8 = 0xfe;

pub const CBW_LENGTH: usize = 31;
pub const CSW_LENGTH: usize = 13;
pub const CBW_SIGNATURE: u32 = 0x4342_5355;
pub const CSW_SIGNATURE: u32 = 0x5342_5355;

pub const TEST_UNIT_READY: u8 = 0x00;
pub const REQUEST_SENSE: u8 = 0x03;
pub const INQUIRY: u8 = 0x12;
pub const MODE_SENSE_6: u8 = 0x1a;
pub const START_STOP_UNIT: u8 = 0x1b;
pub const PREVENT_ALLOW_MEDIUM_REMOVAL: u8 = 0x1e;
pub const READ_FORMAT_CAPACITIES: u8 = 0x23;
pub const READ_CAPACITY_10: u8 = 0x25;
pub const READ_10: u8 = 0x28;
pub const WRITE_10: u8 = 0x2a;
pub const VERIFY_10: u8 = 0x2f;
pub const SYNCHRONIZE_CACHE_10: u8 = 0x35;

/// SCSI's sense keys, and the codes used with them.
pub const NO_SENSE: u8 = 0;
pub const MEDIUM_ERROR: u8 = 3;
pub const ILLEGAL_REQUEST: u8 = 5;
pub const DATA_PROTECT: u8 = 7;
pub const INVALID_COMMAND: u8 = 0x20;
pub const LBA_OUT_OF_RANGE: u8 = 0x21;
pub const INVALID_FIELD_IN_CDB: u8 = 0x24;
pub const WRITE_PROTECTED: u8 = 0x27;
pub const UNRECOVERED_READ_ERROR: u8 = 0x11;
pub const WRITE_ERROR: u8 = 0x0c;

pub const CLASS_MASS_STORAGE: u8 = 8;
pub const SUBCLASS_SCSI: u8 = 6;
pub const PROTOCOL_BULK_ONLY: u8 = 0x50;

pub const BULK_IN: usize = 0;
pub const BULK_OUT: usize = 1;

const ENDPOINTS: [EndpointSpec; 2] = [EndpointSpec::bulk(true), EndpointSpec::bulk(false)];

/// What a disk's blocks are kept on.
pub trait Lun {
    fn blocks(&self) -> u32;
    fn read(&mut self, block: u32, out: &mut [u8; BLOCK]) -> bool;
    fn write(&mut self, block: u32, data: &[u8; BLOCK]) -> bool;
    fn writable(&self) -> bool {
        true
    }
}

/// Where a command's data comes from or goes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Data {
    None,
    /// `length` bytes of the small buffer.
    Answer(usize),
    /// Blocks read from `first`.
    Read {
        first: u32,
        count: u32,
    },
    /// Blocks written from `first`.
    Write {
        first: u32,
        count: u32,
    },
}

impl Data {
    fn length(self) -> u32 {
        match self {
            Data::None => 0,
            Data::Answer(length) => length as u32,
            Data::Read { count, .. } | Data::Write { count, .. } => count * BLOCK as u32,
        }
    }

    fn is_in(self) -> bool {
        matches!(self, Data::Answer(_) | Data::Read { .. })
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Phase {
    /// Waiting for a CBW.
    Command,
    /// Sending `to_move` bytes.
    DataIn,
    /// Taking `to_move` bytes, and any more the host sends up to what it said.
    DataOut,
    /// The CSW, after a halt of the IN endpoint if `halt_first`.
    Status,
    /// A CBW that wasn't one: both endpoints halted until reset recovery.
    NeedsReset,
}

const PASSED: u8 = 0;
const FAILED: u8 = 1;
const PHASE_ERROR: u8 = 2;

pub struct Msc<L: Lun> {
    lun: L,
    phase: Phase,
    tag: u32,
    /// What the host said it would move, dCBWDataTransferLength.
    expected: u32,
    data: Data,
    /// What's to be moved of the data, and what has been.
    to_move: u32,
    moved: u32,
    /// What the host has sent of what it said it would.
    received: u32,
    status: u8,
    /// The IN endpoint halts before the CSW: the host expected more than the device sent, in whole packets.
    halt_first: bool,
    /// The OUT endpoint halts at the next packet: the device won't take what the host's sending.
    refuse_out: bool,
    answer: [u8; 36],
    block: [u8; BLOCK],
    /// How much of `block` is filled, or sent.
    block_at: usize,
    sense: (u8, u8),
    /// The last data packet sent was a whole one.
    last_full: bool,
    vendor: [u8; 8],
    product: [u8; 16],
}

impl<L: Lun> Msc<L> {
    pub const fn new(lun: L, vendor: [u8; 8], product: [u8; 16]) -> Self {
        Self {
            lun,
            phase: Phase::Command,
            tag: 0,
            expected: 0,
            data: Data::None,
            to_move: 0,
            moved: 0,
            received: 0,
            status: PASSED,
            halt_first: false,
            refuse_out: false,
            answer: [0; 36],
            block: [0; BLOCK],
            block_at: 0,
            sense: (NO_SENSE, 0),
            last_full: false,
            vendor,
            product,
        }
    }

    pub fn lun(&mut self) -> &mut L {
        &mut self.lun
    }

    /// Whether it's waiting for the host's reset recovery.
    pub fn needs_reset(&self) -> bool {
        self.phase == Phase::NeedsReset
    }

    fn fail(&mut self, key: u8, code: u8) -> Data {
        self.status = FAILED;
        self.sense = (key, code);
        Data::None
    }

    fn answer(&mut self, bytes: &[u8], allocated: usize) -> Data {
        let length = bytes.len().min(allocated);
        self.answer[..length].copy_from_slice(&bytes[..length]);
        Data::Answer(length)
    }

    /// What a command does, and what data it means to move.
    fn execute(&mut self, cdb: &[u8]) -> Data {
        self.status = PASSED;
        let word = |at: usize| u16::from_be_bytes([cdb[at], cdb[at + 1]]);
        let long = |at: usize| u32::from_be_bytes([cdb[at], cdb[at + 1], cdb[at + 2], cdb[at + 3]]);
        let opcode = cdb[0];
        // The length each command has to be to be read at all.
        let needed = match opcode >> 5 {
            0 => 6,
            1 | 2 => 10,
            _ => 16,
        };
        if cdb.len() < needed {
            return self.fail(ILLEGAL_REQUEST, INVALID_FIELD_IN_CDB);
        }
        let sense = self.sense;
        if opcode != REQUEST_SENSE {
            self.sense = (NO_SENSE, 0);
        }
        match opcode {
            TEST_UNIT_READY | START_STOP_UNIT | PREVENT_ALLOW_MEDIUM_REMOVAL | VERIFY_10 | SYNCHRONIZE_CACHE_10 => {
                Data::None
            }
            REQUEST_SENSE => {
                let mut fixed = [0u8; 18];
                fixed[0] = 0x70;
                fixed[2] = sense.0;
                fixed[7] = 10;
                fixed[12] = sense.1;
                self.sense = (NO_SENSE, 0);
                self.answer(&fixed, usize::from(cdb[4]))
            }
            INQUIRY => {
                // Vital product data pages aren't kept.
                if cdb[1] & 1 != 0 || cdb[2] != 0 {
                    return self.fail(ILLEGAL_REQUEST, INVALID_FIELD_IN_CDB);
                }
                let mut inquiry = [0u8; 36];
                // A direct-access device, removable, SPC-2, response format 2.
                inquiry[..5].copy_from_slice(&[0, 0x80, 4, 2, 31]);
                inquiry[8..16].copy_from_slice(&self.vendor);
                inquiry[16..32].copy_from_slice(&self.product);
                inquiry[32..36].copy_from_slice(b"0.1 ");
                self.answer(&inquiry, usize::from(word(3)))
            }
            MODE_SENSE_6 => {
                let protect = if self.lun.writable() { 0 } else { 0x80 };
                self.answer(&[3, 0, protect, 0], usize::from(cdb[4]))
            }
            READ_FORMAT_CAPACITIES => {
                let mut capacities = [0, 0, 0, 8, 0, 0, 0, 0, 2, 0, 2, 0];
                capacities[4..8].copy_from_slice(&self.lun.blocks().to_be_bytes());
                self.answer(&capacities, usize::from(word(7)))
            }
            READ_CAPACITY_10 => {
                let mut capacity = [0u8; 8];
                capacity[..4].copy_from_slice(&self.lun.blocks().saturating_sub(1).to_be_bytes());
                capacity[4..].copy_from_slice(&(BLOCK as u32).to_be_bytes());
                self.answer(&capacity, 8)
            }
            READ_10 | WRITE_10 => {
                let (first, count) = (long(2), u32::from(word(7)));
                if u64::from(first) + u64::from(count) > u64::from(self.lun.blocks()) {
                    return self.fail(ILLEGAL_REQUEST, LBA_OUT_OF_RANGE);
                }
                if opcode == READ_10 {
                    Data::Read { first, count }
                } else if !self.lun.writable() {
                    self.fail(DATA_PROTECT, WRITE_PROTECTED)
                } else {
                    Data::Write { first, count }
                }
            }
            _ => self.fail(ILLEGAL_REQUEST, INVALID_COMMAND),
        }
    }

    /// A CBW: the command's run, and its data matched against what the host expects, by section 6.7.
    fn command(&mut self, cbw: &[u8]) -> Out {
        let valid = cbw.len() == CBW_LENGTH
            && u32::from_le_bytes([cbw[0], cbw[1], cbw[2], cbw[3]]) == CBW_SIGNATURE
            && cbw[12] & 0x7f == 0
            && cbw[13] == 0
            && (1..=16).contains(&cbw[14]);
        if !valid {
            self.phase = Phase::NeedsReset;
            return Out::Stall;
        }
        self.tag = u32::from_le_bytes([cbw[4], cbw[5], cbw[6], cbw[7]]);
        self.expected = u32::from_le_bytes([cbw[8], cbw[9], cbw[10], cbw[11]]);
        let host_in = cbw[12] & 0x80 != 0;
        let data = self.execute(&cbw[15..15 + usize::from(cbw[14])]);
        self.data = data;
        self.moved = 0;
        self.received = 0;
        self.block_at = 0;
        self.halt_first = false;
        self.refuse_out = false;
        self.last_full = false;
        let intended = data.length();
        self.phase = Phase::Status;
        if self.expected == 0 {
            // Cases 1 to 3: the host expects nothing, so anything the device meant to move is a phase error.
            if intended != 0 {
                self.status = PHASE_ERROR;
            }
        } else if host_in {
            if intended == 0 {
                // Case 4: nothing to send, so the IN endpoint halts before the CSW.
                self.halt_first = true;
            } else if !data.is_in() {
                // Case 10: the device wants to take data the host means to read.
                self.halt_first = true;
                self.status = PHASE_ERROR;
            } else {
                // Cases 5 to 7: what both agree on; more than the host wants is a phase error.
                if intended > self.expected {
                    self.status = PHASE_ERROR;
                }
                self.to_move = intended.min(self.expected);
                self.phase = Phase::DataIn;
            }
        } else if intended == 0 || data.is_in() {
            // Cases 9 and 8: the device won't take what the host sends.
            self.refuse_out = true;
            if intended != 0 {
                self.status = PHASE_ERROR;
            }
            self.phase = Phase::DataOut;
            self.to_move = 0;
        } else {
            // Cases 11 to 13: what both agree on; more than the host sends is a phase error.
            if intended > self.expected {
                self.status = PHASE_ERROR;
            }
            self.to_move = intended.min(self.expected);
            self.phase = Phase::DataOut;
        }
        Out::Ack
    }

    fn csw(&mut self, buffer: &mut [u8]) -> In {
        let residue = self.expected - self.moved;
        let mut csw = [0u8; CSW_LENGTH];
        csw[..4].copy_from_slice(&CSW_SIGNATURE.to_le_bytes());
        csw[4..8].copy_from_slice(&self.tag.to_le_bytes());
        csw[8..12].copy_from_slice(&residue.to_le_bytes());
        csw[12] = self.status;
        buffer[..CSW_LENGTH].copy_from_slice(&csw);
        self.phase = Phase::Command;
        In::Packet(CSW_LENGTH)
    }

    /// The next of the data the host's reading.
    fn send(&mut self, buffer: &mut [u8]) -> In {
        let length = ((self.to_move - self.moved) as usize).min(buffer.len());
        match self.data {
            Data::Answer(_) => {
                let at = self.moved as usize;
                buffer[..length].copy_from_slice(&self.answer[at..at + length]);
            }
            Data::Read { first, .. } => {
                let mut done = 0;
                while done < length {
                    if self.block_at == 0 || self.block_at == BLOCK {
                        let block = first + (self.moved + done as u32) / BLOCK as u32;
                        if !self.lun.read(block, &mut self.block) {
                            self.status = FAILED;
                            self.sense = (MEDIUM_ERROR, UNRECOVERED_READ_ERROR);
                            self.block = [0; BLOCK];
                        }
                        self.block_at = 0;
                    }
                    let part = (length - done).min(BLOCK - self.block_at);
                    buffer[done..done + part].copy_from_slice(&self.block[self.block_at..self.block_at + part]);
                    self.block_at += part;
                    done += part;
                }
            }
            _ => {}
        }
        self.moved += length as u32;
        self.last_full = length == buffer.len();
        if self.moved == self.to_move {
            // Less than the host expects, in whole packets: it would wait for more, so the IN endpoint halts.
            self.halt_first = self.moved < self.expected && self.last_full;
            self.phase = Phase::Status;
        }
        In::Packet(length)
    }

    /// More of what the host's writing.
    fn take(&mut self, data: &[u8]) -> Out {
        if self.refuse_out {
            self.refuse_out = false;
            self.phase = Phase::Status;
            return Out::Stall;
        }
        let used = data.len().min((self.to_move - self.moved) as usize);
        if let Data::Write { first, .. } = self.data {
            let mut done = 0;
            while done < used {
                let part = (used - done).min(BLOCK - self.block_at);
                self.block[self.block_at..self.block_at + part].copy_from_slice(&data[done..done + part]);
                self.block_at += part;
                done += part;
                if self.block_at == BLOCK {
                    let block = first + (self.moved + done as u32) / BLOCK as u32 - 1;
                    if !self.lun.write(block, &self.block) {
                        self.status = FAILED;
                        self.sense = (MEDIUM_ERROR, WRITE_ERROR);
                    }
                    self.block_at = 0;
                }
            }
        }
        self.moved += used as u32;
        // What the host sends beyond what the command takes is let go, and is the residue.
        self.received = (self.received + data.len() as u32).min(self.expected);
        if self.received == self.expected {
            self.phase = Phase::Status;
        }
        Out::Ack
    }
}

impl<L: Lun> Class for Msc<L> {
    fn interfaces(&self) -> u8 {
        1
    }

    fn endpoints(&self) -> &[EndpointSpec] {
        &ENDPOINTS
    }

    fn descriptors(&self, out: &mut Writer<'_>) {
        out.interface(0, 0, 2, (CLASS_MASS_STORAGE, SUBCLASS_SCSI, PROTOCOL_BULK_ONLY), 0);
        out.endpoint(BULK_IN);
        out.endpoint(BULK_OUT);
    }

    fn configured(&mut self, _on: bool) {
        self.phase = Phase::Command;
    }

    fn control(&mut self, setup: &Setup, _data: &[u8], reply: &mut [u8]) -> Result<usize, Stall> {
        if setup.request_type & 0x60 != CLASS || setup.index & 0xff != 0 {
            return Err(Stall);
        }
        let is_in = setup.request_type & TO_HOST != 0;
        match (setup.request, is_in) {
            (BULK_ONLY_RESET, false) if setup.value == 0 && setup.length == 0 => {
                self.phase = Phase::Command;
                Ok(0)
            }
            (GET_MAX_LUN, true) if setup.value == 0 && setup.length == 1 => {
                reply[0] = 0;
                Ok(1)
            }
            _ => Err(Stall),
        }
    }

    fn in_packet(&mut self, endpoint: usize, buffer: &mut [u8]) -> In {
        if endpoint != BULK_IN || buffer.len() < CSW_LENGTH {
            return In::Stall;
        }
        match self.phase {
            Phase::NeedsReset => In::Stall,
            Phase::DataIn => self.send(buffer),
            Phase::Status if self.halt_first => {
                self.halt_first = false;
                In::Stall
            }
            Phase::Status => self.csw(buffer),
            Phase::Command | Phase::DataOut => In::Nak,
        }
    }

    fn out_packet(&mut self, endpoint: usize, data: &[u8]) -> Out {
        if endpoint != BULK_OUT {
            return Out::Stall;
        }
        match self.phase {
            Phase::NeedsReset => Out::Stall,
            Phase::Command => self.command(data),
            Phase::DataOut => self.take(data),
            Phase::DataIn | Phase::Status => Out::Nak,
        }
    }
}

/// `B` blocks in memory: a RAM disk, as Zephyr's `ramdisk`.
pub struct RamDisk<const B: usize> {
    blocks: [[u8; BLOCK]; B],
    pub read_only: bool,
}

impl<const B: usize> Default for RamDisk<B> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const B: usize> RamDisk<B> {
    pub const fn new() -> Self {
        Self {
            blocks: [[0; BLOCK]; B],
            read_only: false,
        }
    }

    pub fn block(&self, block: usize) -> &[u8; BLOCK] {
        &self.blocks[block]
    }

    pub fn block_mut(&mut self, block: usize) -> &mut [u8; BLOCK] {
        &mut self.blocks[block]
    }
}

impl<const B: usize> Lun for RamDisk<B> {
    fn blocks(&self) -> u32 {
        B as u32
    }

    fn read(&mut self, block: u32, out: &mut [u8; BLOCK]) -> bool {
        match self.blocks.get(block as usize) {
            Some(bytes) => {
                out.copy_from_slice(bytes);
                true
            }
            None => false,
        }
    }

    fn write(&mut self, block: u32, data: &[u8; BLOCK]) -> bool {
        match self.blocks.get_mut(block as usize) {
            Some(bytes) => {
                bytes.copy_from_slice(data);
                true
            }
            None => false,
        }
    }

    fn writable(&self) -> bool {
        !self.read_only
    }
}

#[cfg(test)]
mod tests;
