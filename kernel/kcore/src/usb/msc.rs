//! Mass storage, as USB's Bulk-Only Transport 1.0 and SCSI's commands for a block device: a command
//! block wrapper out, the data, and a status wrapper back, which is checked before anything it says is
//! believed. What's done when a step fails is section 5.3 and 6.7 of the transport's specification.

use super::request_type::{CLASS, IN, INTERFACE};
use super::{Pipes, Setup, UsbError};

const CBW_SIGNATURE: u32 = 0x4342_5355;
const CSW_SIGNATURE: u32 = 0x5342_5355;
const CBW_LENGTH: usize = 31;
const CSW_LENGTH: usize = 13;
const FLAG_IN: u8 = 0x80;

const BULK_ONLY_RESET: u8 = 0xff;
const GET_MAX_LUN: u8 = 0xfe;

pub const TEST_UNIT_READY: u8 = 0x00;
pub const REQUEST_SENSE: u8 = 0x03;
pub const INQUIRY: u8 = 0x12;
pub const READ_CAPACITY_10: u8 = 0x25;
pub const READ_10: u8 = 0x28;
pub const WRITE_10: u8 = 0x2a;

/// How many times a unit that isn't ready yet is asked again, as one just attached says it's been reset.
const READY_TRIES: usize = 10;
/// The most blocks a READ(10) or WRITE(10) asks for at once.
const MOST_BLOCKS: usize = 128;

/// What a data stage carries.
pub enum Data<'a> {
    None,
    In(&'a mut [u8]),
    Out(&'a [u8]),
}

impl Data<'_> {
    fn length(&self) -> usize {
        match self {
            Data::None => 0,
            Data::In(buffer) => buffer.len(),
            Data::Out(data) => data.len(),
        }
    }
}

/// How a command ended, by its status wrapper.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Status {
    /// Passed, with this much of the data stage not done.
    Passed { residue: u32 },
    /// The device says the command failed: REQUEST SENSE says why.
    Failed,
}

/// What REQUEST SENSE says.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Sense {
    pub key: u8,
    pub code: u8,
    pub qualifier: u8,
}

pub const SENSE_NOT_READY: u8 = 0x02;
pub const SENSE_UNIT_ATTENTION: u8 = 0x06;

/// What INQUIRY says.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Inquiry {
    pub peripheral_type: u8,
    pub removable: bool,
    pub vendor: [u8; 8],
    pub product: [u8; 16],
}

/// A Bulk-Only device's logical unit, and how far its commands' tags have got.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Bot {
    pub interface: u8,
    pub bulk_in: u8,
    pub bulk_out: u8,
    pub lun: u8,
    tag: u32,
    pub block_size: u32,
    pub blocks: u64,
}

impl Bot {
    pub const fn new(interface: u8, bulk_in: u8, bulk_out: u8) -> Self {
        Self {
            interface,
            bulk_in,
            bulk_out,
            lun: 0,
            tag: 0,
            block_size: 0,
            blocks: 0,
        }
    }

    /// Everything a disk needs before it's used: its LUNs, until it's ready, and its size.
    pub fn start<P: Pipes>(&mut self, pipes: &mut P) -> Result<Inquiry, UsbError> {
        // A device with one LUN may STALL this, which is as good as saying 0.
        let mut max_lun = [0u8; 1];
        let _ = pipes.control_in(
            Setup::new(IN | CLASS | INTERFACE, GET_MAX_LUN, 0, u16::from(self.interface), 1),
            &mut max_lun,
        );
        let inquiry = self.inquiry(pipes)?;
        self.wait_until_ready(pipes)?;
        let (blocks, block_size) = self.read_capacity(pipes)?;
        self.blocks = blocks;
        self.block_size = block_size;
        Ok(inquiry)
    }

    fn next_tag(&mut self) -> u32 {
        self.tag = self.tag.wrapping_add(1);
        self.tag
    }

    /// One command, all three stages of it, recovering as the transport says when one goes wrong.
    pub fn command<P: Pipes>(&mut self, pipes: &mut P, cdb: &[u8], mut data: Data<'_>) -> Result<Status, UsbError> {
        let tag = self.next_tag();
        let length = data.length();
        let mut cbw = [0u8; CBW_LENGTH];
        cbw[0..4].copy_from_slice(&CBW_SIGNATURE.to_le_bytes());
        cbw[4..8].copy_from_slice(&tag.to_le_bytes());
        cbw[8..12].copy_from_slice(&(length as u32).to_le_bytes());
        cbw[12] = if matches!(data, Data::In(_)) { FLAG_IN } else { 0 };
        cbw[13] = self.lun;
        cbw[14] = cdb.len() as u8;
        cbw[15..15 + cdb.len()].copy_from_slice(cdb);
        if let Err(error) = pipes.bulk_out(self.bulk_out, &cbw) {
            // A device that won't take a CBW wants resetting.
            self.reset_recovery(pipes)?;
            return Err(error);
        }

        // A STALL in the data stage ends it, and the status still follows once the halt's cleared.
        let moved = match &mut data {
            Data::None => Ok(0),
            Data::In(buffer) => pipes.bulk_in(self.bulk_in, buffer),
            Data::Out(bytes) => pipes.bulk_out(self.bulk_out, bytes).map(|()| bytes.len()),
        };
        match moved {
            Ok(_) => {}
            Err(UsbError::Stall) => {
                let endpoint = if matches!(data, Data::Out(_)) {
                    self.bulk_out
                } else {
                    self.bulk_in
                };
                pipes.clear_halt(endpoint)?;
            }
            Err(error) => {
                self.reset_recovery(pipes)?;
                return Err(error);
            }
        }

        let mut csw = [0u8; CSW_LENGTH];
        let got = match pipes.bulk_in(self.bulk_in, &mut csw) {
            Err(UsbError::Stall) => {
                // Once more, after clearing it, then the device is reset.
                pipes.clear_halt(self.bulk_in)?;
                pipes.bulk_in(self.bulk_in, &mut csw)
            }
            other => other,
        };
        let got = match got {
            Ok(got) => got,
            Err(error) => {
                self.reset_recovery(pipes)?;
                return Err(error);
            }
        };
        match check_csw(&csw[..got], tag, length) {
            Ok(status) => Ok(status),
            Err(error) => {
                self.reset_recovery(pipes)?;
                Err(error)
            }
        }
    }

    /// Bulk-Only Mass Storage Reset, then each bulk endpoint's halt cleared, which is all that gets a
    /// device that's lost track of where it is back to waiting for a CBW.
    pub fn reset_recovery<P: Pipes>(&mut self, pipes: &mut P) -> Result<(), UsbError> {
        pipes.control_out(
            Setup::new(CLASS | INTERFACE, BULK_ONLY_RESET, 0, u16::from(self.interface), 0),
            &[],
        )?;
        pipes.clear_halt(self.bulk_in)?;
        pipes.clear_halt(self.bulk_out)
    }

    /// A command that has to pass, with REQUEST SENSE's answer if it doesn't.
    fn passed<P: Pipes>(&mut self, pipes: &mut P, cdb: &[u8], data: Data<'_>) -> Result<u32, CommandError> {
        match self.command(pipes, cdb, data)? {
            Status::Passed { residue } => Ok(residue),
            Status::Failed => Err(CommandError::Failed(self.request_sense(pipes)?)),
        }
    }

    pub fn request_sense<P: Pipes>(&mut self, pipes: &mut P) -> Result<Sense, UsbError> {
        let mut sense = [0u8; 18];
        let cdb = [REQUEST_SENSE, 0, 0, 0, sense.len() as u8, 0];
        match self.command(pipes, &cdb, Data::In(&mut sense))? {
            Status::Passed { residue } if (residue as usize) <= sense.len() - 14 => Ok(Sense {
                key: sense[2] & 0x0f,
                code: sense[12],
                qualifier: sense[13],
            }),
            _ => Err(UsbError::Protocol),
        }
    }

    pub fn inquiry<P: Pipes>(&mut self, pipes: &mut P) -> Result<Inquiry, UsbError> {
        let mut answer = [0u8; 36];
        let cdb = [INQUIRY, 0, 0, 0, answer.len() as u8, 0];
        let residue = self
            .passed(pipes, &cdb, Data::In(&mut answer))
            .map_err(CommandError::usb)?;
        // Short of the vendor and product, it hasn't said what it is.
        if residue as usize > answer.len() - 32 {
            return Err(UsbError::Protocol);
        }
        let mut inquiry = Inquiry {
            peripheral_type: answer[0] & 0x1f,
            removable: answer[1] & 0x80 != 0,
            ..Default::default()
        };
        inquiry.vendor.copy_from_slice(&answer[8..16]);
        inquiry.product.copy_from_slice(&answer[16..32]);
        Ok(inquiry)
    }

    /// TEST UNIT READY until it is, as each attention the device has to give, such as having been
    /// reset, fails it once.
    pub fn wait_until_ready<P: Pipes>(&mut self, pipes: &mut P) -> Result<(), UsbError> {
        for _ in 0..READY_TRIES {
            match self.passed(pipes, &[TEST_UNIT_READY, 0, 0, 0, 0, 0], Data::None) {
                Ok(_) => return Ok(()),
                Err(CommandError::Failed(sense))
                    if sense.key == SENSE_UNIT_ATTENTION || sense.key == SENSE_NOT_READY => {}
                Err(error) => return Err(error.usb()),
            }
        }
        Err(UsbError::Timeout)
    }

    /// The number of blocks and their size.
    pub fn read_capacity<P: Pipes>(&mut self, pipes: &mut P) -> Result<(u64, u32), UsbError> {
        let mut answer = [0u8; 8];
        let cdb = [READ_CAPACITY_10, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        let residue = self
            .passed(pipes, &cdb, Data::In(&mut answer))
            .map_err(CommandError::usb)?;
        if residue != 0 {
            return Err(UsbError::Protocol);
        }
        let last = u32::from_be_bytes([answer[0], answer[1], answer[2], answer[3]]);
        let block_size = u32::from_be_bytes([answer[4], answer[5], answer[6], answer[7]]);
        // All ones says it's too big for this command, and READ(10) couldn't reach it all anyway.
        if last == u32::MAX || block_size == 0 {
            return Err(UsbError::Unsupported);
        }
        Ok((u64::from(last) + 1, block_size))
    }

    fn check_range(&self, block: u64, length: usize) -> Result<usize, UsbError> {
        let size = self.block_size as usize;
        if size == 0 || !length.is_multiple_of(size) {
            return Err(UsbError::Unsupported);
        }
        let count = (length / size) as u64;
        if block.checked_add(count).is_none_or(|end| end > self.blocks) {
            return Err(UsbError::Unsupported);
        }
        Ok(size)
    }

    fn rw_cdb(operation: u8, block: u64, count: usize) -> [u8; 10] {
        let [a, b, c, d] = (block as u32).to_be_bytes();
        let [e, f] = (count as u16).to_be_bytes();
        [operation, 0, a, b, c, d, 0, e, f, 0]
    }

    /// Whole blocks from `block`, as many as `buffer` holds.
    pub fn read<P: Pipes>(&mut self, pipes: &mut P, block: u64, buffer: &mut [u8]) -> Result<(), UsbError> {
        let size = self.check_range(block, buffer.len())?;
        for (index, chunk) in buffer.chunks_mut(size * MOST_BLOCKS).enumerate() {
            let at = block + (index * MOST_BLOCKS) as u64;
            let cdb = Self::rw_cdb(READ_10, at, chunk.len() / size);
            let residue = self.passed(pipes, &cdb, Data::In(chunk)).map_err(CommandError::usb)?;
            if residue != 0 {
                return Err(UsbError::Protocol);
            }
        }
        Ok(())
    }

    /// Whole blocks from `block`, as many as `data` holds.
    pub fn write<P: Pipes>(&mut self, pipes: &mut P, block: u64, data: &[u8]) -> Result<(), UsbError> {
        let size = self.check_range(block, data.len())?;
        for (index, chunk) in data.chunks(size * MOST_BLOCKS).enumerate() {
            let at = block + (index * MOST_BLOCKS) as u64;
            let cdb = Self::rw_cdb(WRITE_10, at, chunk.len() / size);
            let residue = self.passed(pipes, &cdb, Data::Out(chunk)).map_err(CommandError::usb)?;
            if residue != 0 {
                return Err(UsbError::Protocol);
            }
        }
        Ok(())
    }
}

/// A command that failed, by transport or by the device's own account of it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum CommandError {
    Usb(UsbError),
    Failed(Sense),
}

impl CommandError {
    fn usb(self) -> UsbError {
        match self {
            CommandError::Usb(error) => error,
            CommandError::Failed(_) => UsbError::Transaction,
        }
    }
}

impl From<UsbError> for CommandError {
    fn from(error: UsbError) -> Self {
        CommandError::Usb(error)
    }
}

/// Whether a CSW is valid, by section 6.3: its size, signature and tag, and meaningful: a status it
/// can have and a residue no more than was asked for. A phase error is the device asking to be reset.
pub fn check_csw(csw: &[u8], tag: u32, length: usize) -> Result<Status, UsbError> {
    if csw.len() != CSW_LENGTH {
        return Err(UsbError::Protocol);
    }
    let word = |at: usize| u32::from_le_bytes([csw[at], csw[at + 1], csw[at + 2], csw[at + 3]]);
    if word(0) != CSW_SIGNATURE || word(4) != tag {
        return Err(UsbError::Protocol);
    }
    let residue = word(8);
    if residue as usize > length {
        return Err(UsbError::Protocol);
    }
    match csw[12] {
        0 => Ok(Status::Passed { residue }),
        1 => Ok(Status::Failed),
        _ => Err(UsbError::Protocol),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::usb::fake::{Descriptors, FakeDevice, Fault};

    fn started() -> (FakeDevice, Bot) {
        let mut device = FakeDevice::new(Descriptors::storage());
        let mut bot = Bot::new(0, 0x81, 0x02);
        let inquiry = bot.start(&mut device).unwrap();
        assert_eq!(&inquiry.vendor, b"QEMU    ");
        (device, bot)
    }

    #[test]
    fn a_disk_says_its_size_after_its_attention() {
        let (device, bot) = started();
        assert_eq!((bot.blocks, bot.block_size), (device.disk.len() as u64 / 512, 512));
        // The unit attention, then ready.
        assert_eq!(device.commands.iter().filter(|op| **op == TEST_UNIT_READY).count(), 2);
    }

    #[test]
    fn what_is_written_is_read_back() {
        let (mut device, mut bot) = started();
        let data: std::vec::Vec<u8> = (0..512 * 300).map(|i| (i * 7 + i / 512) as u8).collect();
        bot.write(&mut device, 5, &data).unwrap();
        assert_eq!(&device.disk[5 * 512..305 * 512], &data[..]);
        let mut back = std::vec![0u8; data.len()];
        bot.read(&mut device, 5, &mut back).unwrap();
        assert_eq!(back, data);
        // In pieces of no more than 128 blocks.
        assert!(device.largest_transfer <= 128 * 512);
    }

    #[test]
    fn the_end_of_the_disk_is_kept_to() {
        let (mut device, mut bot) = started();
        let mut buffer = [0u8; 1024];
        assert_eq!(
            bot.read(&mut device, bot.blocks - 1, &mut buffer),
            Err(UsbError::Unsupported)
        );
        assert_eq!(bot.read(&mut device, 0, &mut buffer[..100]), Err(UsbError::Unsupported));
        bot.read(&mut device, bot.blocks - 2, &mut buffer).unwrap();
    }

    #[test]
    fn a_csw_with_the_wrong_signature_tag_or_size_is_not_believed() {
        for fault in [
            Fault::CswSignature,
            Fault::CswTag,
            Fault::CswShort,
            Fault::CswResidue,
            Fault::PhaseError,
        ] {
            let (mut device, mut bot) = started();
            device.fault = Some(fault);
            let mut buffer = [0u8; 512];
            assert_eq!(
                bot.read(&mut device, 0, &mut buffer),
                Err(UsbError::Protocol),
                "{fault:?}"
            );
            // And the device is reset, then works again.
            assert_eq!(device.resets, 1, "{fault:?}");
            bot.read(&mut device, 0, &mut buffer).unwrap();
        }
    }

    #[test]
    fn a_stalled_data_stage_still_reads_its_status() {
        let (mut device, mut bot) = started();
        device.fault = Some(Fault::StallDataIn);
        let mut buffer = [0u8; 512];
        // The device says it failed, after the halt's cleared, and the sense is what it says.
        assert_eq!(bot.read(&mut device, 0, &mut buffer), Err(UsbError::Transaction));
        assert_eq!(device.halts_cleared, [0x81]);
        // Cleared before the CSW's asked for, so that isn't STALLed too.
        assert_eq!(device.stalls, 1);
        assert_eq!(device.resets, 0);
        bot.read(&mut device, 0, &mut buffer).unwrap();
    }

    #[test]
    fn a_stalled_status_is_asked_for_again() {
        let (mut device, mut bot) = started();
        device.fault = Some(Fault::StallCsw);
        let mut buffer = [0u8; 512];
        bot.read(&mut device, 0, &mut buffer).unwrap();
        assert_eq!(device.halts_cleared, [0x81]);
    }

    #[test]
    fn a_failed_command_is_failed_by_its_sense() {
        let (mut device, mut bot) = started();
        device.fault = Some(Fault::FailCommand);
        let mut buffer = [0u8; 512];
        assert_eq!(bot.read(&mut device, 0, &mut buffer), Err(UsbError::Transaction));
        assert_eq!(device.commands.last(), Some(&REQUEST_SENSE));
    }

    #[test]
    fn csws() {
        let mut csw = [0u8; 13];
        csw[0..4].copy_from_slice(&CSW_SIGNATURE.to_le_bytes());
        csw[4..8].copy_from_slice(&7u32.to_le_bytes());
        csw[8..12].copy_from_slice(&4u32.to_le_bytes());
        assert_eq!(check_csw(&csw, 7, 8), Ok(Status::Passed { residue: 4 }));
        assert_eq!(check_csw(&csw, 7, 3), Err(UsbError::Protocol));
        assert_eq!(check_csw(&csw, 8, 8), Err(UsbError::Protocol));
        csw[12] = 1;
        assert_eq!(check_csw(&csw, 7, 8), Ok(Status::Failed));
        csw[12] = 2;
        assert_eq!(check_csw(&csw, 7, 8), Err(UsbError::Protocol));
    }
}
