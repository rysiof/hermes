//! Devices that are only code, for the class drivers to be tested against on the host: descriptors like
//! QEMU's devices', and a Bulk-Only disk that can be told to go wrong in each way the transport allows.

use super::msc::{INQUIRY, READ_10, READ_CAPACITY_10, REQUEST_SENSE, TEST_UNIT_READY, WRITE_10};
use super::{Pipes, Setup, UsbError, desc};
use std::vec;
use std::vec::Vec;

pub struct Descriptors {
    pub device: [u8; 18],
    pub config: Vec<u8>,
    pub strings: Vec<(u8, Vec<u8>)>,
    pub strings_stall: bool,
    pub config_short_by: usize,
    pub device_short_by: usize,
}

fn string(text: &str) -> Vec<u8> {
    let mut bytes = vec![0, desc::STRING];
    for unit in text.encode_utf16() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    bytes[0] = bytes.len() as u8;
    bytes
}

fn device(vendor: u16, product: u16, class: u8, max_packet0: u8) -> [u8; 18] {
    let [v0, v1] = vendor.to_le_bytes();
    let [p0, p1] = product.to_le_bytes();
    [
        18,
        1,
        0x00,
        0x02,
        class,
        0,
        0,
        max_packet0,
        v0,
        v1,
        p0,
        p1,
        0,
        0,
        1,
        2,
        3,
        1,
    ]
}

impl Descriptors {
    fn with(device: [u8; 18], config: &[u8], product: &str) -> Self {
        Self {
            device,
            config: config.to_vec(),
            strings: vec![
                (0, vec![4, 3, 0x09, 0x04]),
                (1, string("QEMU")),
                (2, string(product)),
                (3, string("1-0000:00:02.0-1")),
            ],
            strings_stall: false,
            config_short_by: 0,
            device_short_by: 0,
        }
    }

    pub fn storage() -> Self {
        let config = [
            9, 2, 32, 0, 1, 1, 0, 0xc0, 50, //
            9, 4, 0, 0, 2, 8, 6, 0x50, 0, //
            7, 5, 0x81, 2, 64, 0, 0, //
            7, 5, 0x02, 2, 64, 0, 0,
        ];
        Self::with(device(0x46f4, 0x0001, 0, 64), &config, "QEMU USB HARDDRIVE")
    }

    pub fn keyboard() -> Self {
        let config = [
            9, 2, 34, 0, 1, 1, 0, 0xa0, 50, //
            9, 4, 0, 0, 1, 3, 1, 1, 0, //
            9, 0x21, 0x11, 1, 0, 1, 0x22, 63, 0, //
            7, 5, 0x81, 3, 8, 0, 7,
        ];
        Self::with(device(0x0627, 0x0001, 0, 8), &config, "QEMU USB Keyboard")
    }

    pub fn ftdi() -> Self {
        let config = [
            9, 2, 32, 0, 1, 1, 0, 0x80, 50, //
            9, 4, 0, 0, 2, 0xff, 0xff, 0xff, 0, //
            7, 5, 0x81, 2, 64, 0, 0, //
            7, 5, 0x02, 2, 64, 0, 0,
        ];
        Self::with(device(0x0403, 0x6001, 0, 8), &config, "QEMU USB SERIAL")
    }

    pub fn cdc_acm() -> Self {
        let config = [
            9, 2, 53, 0, 2, 1, 0, 0x80, 50, //
            9, 4, 0, 0, 1, 2, 2, 1, 0, //
            5, 0x24, 0, 0x10, 1, // header functional descriptor
            7, 5, 0x81, 3, 16, 0, 16, //
            9, 4, 1, 0, 2, 0x0a, 0, 0, 0, //
            7, 5, 0x82, 2, 64, 0, 0, //
            7, 5, 0x03, 2, 64, 0, 0,
        ];
        Self::with(device(0x2fe3, 0x0001, 2, 64), &config, "ACM")
    }

    pub fn hub() -> Self {
        let config = [
            9, 2, 25, 0, 1, 1, 0, 0xe0, 0, //
            9, 4, 0, 0, 1, 9, 0, 0, 0, //
            7, 5, 0x81, 3, 1, 0, 0xff,
        ];
        Self::with(device(0x0409, 0x55aa, 9, 8), &config, "QEMU USB Hub")
    }
}

/// One thing for the disk to get wrong, on the next READ(10).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Fault {
    CswSignature,
    CswTag,
    CswShort,
    CswResidue,
    PhaseError,
    StallDataIn,
    StallCsw,
    FailCommand,
}

enum State {
    Cbw,
    DataIn(Vec<u8>),
    DataOut { block: usize, left: usize },
    Csw,
}

pub struct FakeDevice {
    pub descriptors: Descriptors,
    pub requests: Vec<Setup>,
    pub disk: Vec<u8>,
    pub commands: Vec<u8>,
    pub fault: Option<Fault>,
    pub resets: usize,
    pub halts_cleared: Vec<u8>,
    /// Reads of bulk IN that it's STALLed.
    pub stalls: usize,
    pub largest_transfer: usize,
    attention: bool,
    halted_in: bool,
    state: State,
    tag: u32,
    length: u32,
    direction_in: bool,
    residue: u32,
    status: u8,
    /// The fault for the command now running.
    now: Option<Fault>,
}

impl FakeDevice {
    pub fn new(descriptors: Descriptors) -> Self {
        Self {
            descriptors,
            requests: Vec::new(),
            disk: (0..512 * 1024).map(|i| (i / 512) as u8).collect(),
            commands: Vec::new(),
            fault: None,
            resets: 0,
            halts_cleared: Vec::new(),
            stalls: 0,
            largest_transfer: 0,
            attention: true,
            halted_in: false,
            state: State::Cbw,
            tag: 0,
            length: 0,
            direction_in: false,
            residue: 0,
            status: 0,
            now: None,
        }
    }

    fn execute(&mut self, cdb: &[u8]) {
        let op = cdb[0];
        self.commands.push(op);
        self.residue = 0;
        self.status = 0;
        if op == READ_10 {
            self.now = self.fault.take();
        }
        if self.attention && op != INQUIRY && op != REQUEST_SENSE {
            self.fail();
            return;
        }
        let block = |cdb: &[u8]| u32::from_be_bytes([cdb[2], cdb[3], cdb[4], cdb[5]]) as usize;
        let count = |cdb: &[u8]| usize::from(u16::from_be_bytes([cdb[7], cdb[8]]));
        let data = match op {
            TEST_UNIT_READY => {
                self.state = State::Csw;
                return;
            }
            INQUIRY => {
                let mut answer = vec![0u8; 36];
                answer[1] = 0x80;
                answer[8..16].copy_from_slice(b"QEMU    ");
                answer[16..32].copy_from_slice(b"QEMU HARDDISK   ");
                answer
            }
            REQUEST_SENSE => {
                let mut sense = vec![0u8; 18];
                sense[0] = 0x70;
                if self.attention {
                    sense[2] = 0x06;
                    sense[12] = 0x29;
                    self.attention = false;
                } else {
                    sense[2] = 0x03;
                    sense[12] = 0x11;
                }
                sense
            }
            READ_CAPACITY_10 => {
                let mut answer = ((self.disk.len() / 512 - 1) as u32).to_be_bytes().to_vec();
                answer.extend_from_slice(&512u32.to_be_bytes());
                answer
            }
            READ_10 => {
                if self.now == Some(Fault::FailCommand) {
                    self.now = None;
                    self.fail();
                    return;
                }
                let start = block(cdb) * 512;
                self.disk[start..start + count(cdb) * 512].to_vec()
            }
            WRITE_10 => {
                self.state = State::DataOut {
                    block: block(cdb),
                    left: count(cdb) * 512,
                };
                return;
            }
            _ => {
                self.status = 1;
                self.state = State::Csw;
                return;
            }
        };
        self.state = State::DataIn(data);
    }

    /// A command refused: a data stage the host expects to read is stalled, as section 6.7.2 has it.
    fn fail(&mut self) {
        self.status = 1;
        self.residue = self.length;
        self.state = State::Csw;
        if self.length > 0 && self.direction_in {
            self.halted_in = true;
        }
    }

    fn csw(&mut self) -> Vec<u8> {
        let fault = self.now.take();
        let mut csw = Vec::new();
        let signature: u32 = if fault == Some(Fault::CswSignature) {
            0x5342_5356
        } else {
            0x5342_5355
        };
        csw.extend_from_slice(&signature.to_le_bytes());
        let tag = if fault == Some(Fault::CswTag) {
            self.tag + 1
        } else {
            self.tag
        };
        csw.extend_from_slice(&tag.to_le_bytes());
        let residue = if fault == Some(Fault::CswResidue) {
            self.length + 1
        } else {
            self.residue
        };
        csw.extend_from_slice(&residue.to_le_bytes());
        csw.push(if fault == Some(Fault::PhaseError) {
            2
        } else {
            self.status
        });
        if fault == Some(Fault::CswShort) {
            csw.pop();
        }
        csw
    }
}

fn reply(source: &[u8], setup: Setup, buffer: &mut [u8], short_by: usize) -> usize {
    let length = source.len().min(usize::from(setup.length)).min(buffer.len());
    let length = if usize::from(setup.length) > 9 {
        length - short_by.min(length)
    } else {
        length
    };
    buffer[..length].copy_from_slice(&source[..length]);
    length
}

impl Pipes for FakeDevice {
    fn control_in(&mut self, setup: Setup, buffer: &mut [u8]) -> Result<usize, UsbError> {
        self.requests.push(setup);
        let [index, kind] = setup.value.to_le_bytes();
        match (setup.request_type, setup.request, kind) {
            (0x80, 6, desc::DEVICE) => {
                let device = self.descriptors.device;
                Ok(reply(&device, setup, buffer, self.descriptors.device_short_by))
            }
            (0x80, 6, desc::CONFIGURATION) => {
                let config = self.descriptors.config.clone();
                Ok(reply(&config, setup, buffer, self.descriptors.config_short_by))
            }
            (0x80, 6, desc::STRING) => {
                if self.descriptors.strings_stall {
                    return Err(UsbError::Stall);
                }
                let found = self
                    .descriptors
                    .strings
                    .iter()
                    .find(|(i, _)| *i == index)
                    .map(|(_, s)| s.clone());
                found.map(|s| reply(&s, setup, buffer, 0)).ok_or(UsbError::Stall)
            }
            (0xa1, 0xfe, _) => {
                buffer[0] = 0;
                Ok(1)
            }
            _ => Err(UsbError::Stall),
        }
    }

    fn control_out(&mut self, setup: Setup, _data: &[u8]) -> Result<(), UsbError> {
        self.requests.push(setup);
        if (setup.request_type, setup.request) == (0x21, 0xff) {
            self.resets += 1;
            self.state = State::Cbw;
            self.now = None;
        }
        Ok(())
    }

    fn bulk_in(&mut self, endpoint: u8, buffer: &mut [u8]) -> Result<usize, UsbError> {
        assert_eq!(endpoint, 0x81);
        if self.halted_in {
            self.stalls += 1;
            return Err(UsbError::Stall);
        }
        match core::mem::replace(&mut self.state, State::Cbw) {
            State::DataIn(data) => {
                if self.now == Some(Fault::StallDataIn) {
                    self.now = None;
                    self.halted_in = true;
                    self.status = 1;
                    self.residue = self.length;
                    self.state = State::Csw;
                    self.stalls += 1;
                    return Err(UsbError::Stall);
                }
                let length = data.len().min(buffer.len());
                self.largest_transfer = self.largest_transfer.max(length);
                buffer[..length].copy_from_slice(&data[..length]);
                self.residue = self.length - length as u32;
                self.state = State::Csw;
                Ok(length)
            }
            State::Csw => {
                if self.now == Some(Fault::StallCsw) {
                    self.now = None;
                    self.halted_in = true;
                    self.state = State::Csw;
                    self.stalls += 1;
                    return Err(UsbError::Stall);
                }
                let csw = self.csw();
                buffer[..csw.len()].copy_from_slice(&csw);
                Ok(csw.len())
            }
            other => {
                self.state = other;
                Err(UsbError::Stall)
            }
        }
    }

    fn bulk_out(&mut self, endpoint: u8, data: &[u8]) -> Result<(), UsbError> {
        assert_eq!(endpoint, 0x02);
        match core::mem::replace(&mut self.state, State::Cbw) {
            State::Cbw => {
                assert_eq!(data.len(), 31);
                assert_eq!(&data[0..4], b"USBC");
                self.tag = u32::from_le_bytes([data[4], data[5], data[6], data[7]]);
                self.length = u32::from_le_bytes([data[8], data[9], data[10], data[11]]);
                self.direction_in = data[12] & 0x80 != 0;
                let cdb = data[15..15 + usize::from(data[14])].to_vec();
                self.execute(&cdb);
                Ok(())
            }
            State::DataOut { block, left } => {
                assert_eq!(data.len(), left);
                self.largest_transfer = self.largest_transfer.max(data.len());
                self.disk[block * 512..block * 512 + left].copy_from_slice(data);
                self.state = State::Csw;
                Ok(())
            }
            other => {
                self.state = other;
                Err(UsbError::Stall)
            }
        }
    }

    fn clear_halt(&mut self, endpoint: u8) -> Result<(), UsbError> {
        self.halts_cleared.push(endpoint);
        if endpoint == 0x81 {
            self.halted_in = false;
        }
        Ok(())
    }
}
