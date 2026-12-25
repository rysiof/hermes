//! AHCI, Serial ATA's host controller interface: Zephyr has no driver for it, nor any ATA disk, so this is
//! from the AHCI and ATA specifications, held to what NVMe here is held to. No hardware: the controller's
//! registers are a [`Regs`] and the memory it shares a [`SharedMemory`], so all of it runs on the host against
//! a model of a controller, and on QEMU's `ich9-ahci` through `hermes_drivers::storage::ahci`.
//!
//! Each port has a command list and a place for the FISes it receives, in the shared memory; the ports share
//! one command table and one data buffer of [`DATA_SIZE`] bytes, as one command is outstanding at a time,
//! on the whole controller. A command is a register FIS in the table, a header for it in slot 0 of the port's
//! list, and the slot's bit in the port's CI; it's done when the controller clears that bit, and failed if the
//! port's interrupt status says a task file error or a fatal one first. A port whose command failed has
//! stopped, and is stopped and started again by its ST bit before anything else, as the specification's
//! section 6.2.2.1 has it: with a COMRESET between, a reset of the device by its link, if the device is still
//! busy, as a port mustn't be started with one that is.
//!
//! A command given up on still owns the table and the data buffer: a late read would land on the next
//! write's data, which would reach the disk as success. The controller is made to give them back, by
//! clearing the port's ST and waiting for its CR to follow, after which it should touch nothing. The device
//! still has the command, though, whatever its status says of being busy, so it's always reset: QEMU's
//! controller doesn't say so, and goes on to finish the transfer it stopped, unless it's reset. If CR never
//! clears, nothing more is sent to any port, the buffer being everyone's, until a later command finds it has,
//! or the controller's started again and so reset. A device that doesn't come back from its reset has only its
//! own port stopped, and is reset again for each command it's next asked to do.

use super::nvme::Wait;
use super::{SECTOR_SIZE, StorageError};
use crate::regs::Regs;
use crate::virtio::SharedMemory;

/// The controller's own registers, and a port's, by offset.
pub mod reg {
    pub const CAP: usize = 0x00;
    pub const GHC: usize = 0x04;
    pub const IS: usize = 0x08;
    pub const PI: usize = 0x0c;
    pub const VS: usize = 0x10;
    pub const PORTS: usize = 0x100;
    pub const PORT_SIZE: usize = 0x80;

    pub const PX_CLB: usize = 0x00;
    pub const PX_CLBU: usize = 0x04;
    pub const PX_FB: usize = 0x08;
    pub const PX_FBU: usize = 0x0c;
    pub const PX_IS: usize = 0x10;
    pub const PX_IE: usize = 0x14;
    pub const PX_CMD: usize = 0x18;
    pub const PX_TFD: usize = 0x20;
    pub const PX_SIG: usize = 0x24;
    pub const PX_SSTS: usize = 0x28;
    pub const PX_SCTL: usize = 0x2c;
    pub const PX_SERR: usize = 0x30;
    pub const PX_CI: usize = 0x38;
}

const GHC_RESET: u32 = 1 << 0;
pub const GHC_INTERRUPTS: u32 = 1 << 1;
const GHC_AHCI: u32 = 1 << 31;
const CAP_64_BIT: u32 = 1 << 31;

const CMD_START: u32 = 1 << 0;
const CMD_SPIN_UP: u32 = 1 << 1;
const CMD_POWER_ON: u32 = 1 << 2;
const CMD_FIS_RECEIVE: u32 = 1 << 4;
const CMD_FIS_RUNNING: u32 = 1 << 14;
const CMD_LIST_RUNNING: u32 = 1 << 15;

const TFD_DATA_REQUEST: u32 = 1 << 3;
const TFD_BUSY: u32 = 1 << 7;

/// A register FIS from the device: a command's done.
const IS_D2H: u32 = 1 << 0;
const IS_PIO_SETUP: u32 = 1 << 1;
const IS_INTERFACE_FATAL: u32 = 1 << 27;
const IS_HOST_DATA: u32 = 1 << 28;
const IS_HOST_FATAL: u32 = 1 << 29;
const IS_TASK_FILE: u32 = 1 << 30;
/// Any of which means the command didn't work, and the port's stopped. The interface's non-fatal error, bit 26,
/// isn't one: a FIS that didn't get across is sent again, and the controller goes on.
const IS_ERRORS: u32 = IS_INTERFACE_FATAL | IS_HOST_DATA | IS_HOST_FATAL | IS_TASK_FILE;

const DET_MASK: u32 = 0xf;
/// In a port's status: a device is there, and the link to it is up.
const DET_ESTABLISHED: u32 = 3;
/// In its control: send COMRESET for as long as it says so.
const DET_INITIALIZE: u32 = 1;
/// How long nothing at all has to be on a link before it's taken for a port with no device. A device has 10 ms
/// to answer a COMRESET, and the controller's own reset, which sends one, takes its link down too.
const LINK_MS: u32 = 50;

const SIGNATURE_DISK: u32 = 0x0000_0101;
const SIGNATURE_PACKET: u32 = 0xeb14_0101;

mod ata {
    pub const READ_DMA_EXT: u8 = 0x25;
    pub const WRITE_DMA_EXT: u8 = 0x35;
    pub const FLUSH_CACHE_EXT: u8 = 0xea;
    pub const IDENTIFY: u8 = 0xec;
    /// The device register's bit for addressing by block.
    pub const DEVICE_LBA: u8 = 1 << 6;
}

const FIS_HOST_TO_DEVICE: u8 = 0x27;
/// The FIS is a command, not a change of the control register.
const FIS_COMMAND: u8 = 1 << 7;
/// A register FIS's length in double words, for a command header.
const FIS_LENGTH: u32 = 5;
const HEADER_WRITE: u32 = 1 << 6;

/// The most ports kept track of: the ICH9 has six.
pub const MAX_PORTS: usize = 8;
const PAGE: usize = 4096;

/// Where everything is in the shared memory.
pub mod layout {
    use super::*;
    /// Each port's command list, 1 KiB of it, and after it the 256 bytes its received FISes go in.
    pub const PORT: usize = 0x800;
    pub const LIST: usize = 0;
    pub const RECEIVED: usize = 0x400;
    /// The one command table: the FIS, room for a packet command, and from 0x80 its PRD table.
    pub const TABLE: usize = MAX_PORTS * PORT;
    pub const TABLE_PRDT: usize = 0x80;
    pub const DATA: usize = TABLE + PAGE;
}

/// What a transfer can be at most, through the buffer: 64 KiB, so 128 sectors, in one PRD.
pub const DATA_SIZE: usize = 16 * PAGE;

/// The sectors 48 bits can address.
const MAX_SECTORS: u64 = 1 << 48;

/// Waiting, for a command as NVMe's is, and for a time of its own length where the link's needs one.
pub trait Pause: Wait {
    /// At least this long.
    fn pause_ms(&mut self, ms: u32);
}
/// The shared memory needed.
pub const MEMORY: usize = layout::DATA + DATA_SIZE;

/// What's on a port.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    /// An ATA disk, which is all that's driven.
    Disk,
    /// A packet device: a CD-ROM drive, which speaks SCSI's commands in ATA's.
    Packet,
    /// Something whose signature is neither's: a port multiplier, or an enclosure.
    Other,
}

/// A device on a port, and for a disk what Identify Device said.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Drive {
    pub port: u8,
    pub kind: Kind,
    /// How many logical sectors, and the size of one. 0 for anything but a disk with 48-bit addresses.
    pub sectors: u64,
    pub sector_size: u32,
    /// As ATA has them: padded with spaces.
    pub serial: [u8; 20],
    pub firmware: [u8; 8],
    pub model: [u8; 40],
    /// How many commands it would queue, or 0 if it has no native command queuing. None are queued here.
    pub queue_depth: u8,
}

impl Drive {
    const fn new(port: u8, kind: Kind) -> Self {
        Self {
            port,
            kind,
            sectors: 0,
            sector_size: 0,
            serial: [b' '; 20],
            firmware: [b' '; 8],
            model: [b' '; 40],
            queue_depth: 0,
        }
    }
}

/// A command's register FIS, as much of it as is used.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct Command {
    pub command: u8,
    pub lba: u64,
    pub count: u16,
}

impl Command {
    /// The FIS's twenty bytes.
    pub fn fis(&self) -> [u8; 20] {
        let lba = self.lba.to_le_bytes();
        let count = self.count.to_le_bytes();
        let mut fis = [0; 20];
        fis[0] = FIS_HOST_TO_DEVICE;
        fis[1] = FIS_COMMAND;
        fis[2] = self.command;
        fis[4..7].copy_from_slice(&lba[..3]);
        fis[7] = ata::DEVICE_LBA;
        fis[8..11].copy_from_slice(&lba[3..6]);
        fis[12] = count[0];
        fis[13] = count[1];
        fis
    }
}

/// Which way a command's data goes, and how much of the buffer it is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Data {
    None,
    In(usize),
    Out(usize),
}

/// An ATA string: its characters are in pairs, the second of each first.
fn ata_string<const N: usize>(words: &[u8]) -> [u8; N] {
    let mut out = [b' '; N];
    for (index, byte) in out.iter_mut().enumerate() {
        if let Some(raw) = words.get(index ^ 1) {
            *byte = *raw;
        }
    }
    out
}

/// What Identify Device's 512 bytes say of a disk on `port`. `Unsupported` for one this can't use: without
/// 48-bit addresses, which every disk past 128 GiB and every SATA disk made has, or with more sectors than
/// those can say, whose addresses would be cut short and land on others.
pub fn identify(port: u8, data: &[u8; SECTOR_SIZE]) -> Result<Drive, StorageError> {
    let word = |index: usize| u16::from_le_bytes([data[2 * index], data[2 * index + 1]]);
    // Not an ATA device at all, by the top bit of its first word, or one with no LBA.
    if word(0) & 1 << 15 != 0 || word(49) & 1 << 9 == 0 || word(83) & 1 << 10 == 0 {
        return Err(StorageError::Unsupported);
    }
    let sectors = (0..4).fold(0u64, |sectors, index| {
        sectors | u64::from(word(100 + index)) << (16 * index)
    });
    if sectors > MAX_SECTORS {
        return Err(StorageError::Unsupported);
    }
    // Word 106 says whether a logical sector is other than 512 bytes, if its top two bits are 01, and words
    // 117 and 118 then how many words it is.
    let sizes = word(106);
    let sector_size = if sizes & 0xc000 == 0x4000 && sizes & 1 << 12 != 0 {
        (u32::from(word(117)) | u32::from(word(118)) << 16).saturating_mul(2)
    } else {
        SECTOR_SIZE as u32
    };
    Ok(Drive {
        port,
        kind: Kind::Disk,
        sectors,
        sector_size,
        serial: ata_string(&data[20..40]),
        firmware: ata_string(&data[46..54]),
        model: ata_string(&data[54..94]),
        queue_depth: if word(76) & 1 << 8 != 0 {
            (word(75) & 0x1f) as u8 + 1
        } else {
            0
        },
    })
}

/// A controller, started or not.
pub struct Ahci<R: Regs, M: SharedMemory> {
    regs: R,
    memory: M,
    drives: [Option<Drive>; MAX_PORTS],
    version: u32,
    started: bool,
    /// A port whose command was given up on and that wouldn't stop, so still owns the table and the buffer.
    stuck: Option<u8>,
    /// Ports, a bit each, stopped and waiting for a device that was reset and hasn't come back. The buffer
    /// isn't theirs.
    down: u32,
    /// Ports stopped after a command of theirs failed or was given up on.
    recoveries: u32,
}

impl<R: Regs, M: SharedMemory> Ahci<R, M> {
    /// Takes the controller and its memory, which must be at least [`MEMORY`] bytes and page-aligned.
    pub fn new(regs: R, memory: M) -> Result<Self, StorageError> {
        if memory.size() < MEMORY || !memory.base().is_multiple_of(PAGE as u64) {
            return Err(StorageError::Unsupported);
        }
        Ok(Self {
            regs,
            memory,
            drives: [None; MAX_PORTS],
            version: 0,
            started: false,
            stuck: None,
            down: 0,
            recoveries: 0,
        })
    }

    fn port_read(&mut self, port: u8, register: usize) -> u32 {
        self.regs
            .read(reg::PORTS + usize::from(port) * reg::PORT_SIZE + register)
    }

    fn port_write(&mut self, port: u8, register: usize, value: u32) {
        self.regs
            .write(reg::PORTS + usize::from(port) * reg::PORT_SIZE + register, value);
    }

    /// Waits for bits of a port's register to be as wanted.
    fn port_until(
        &mut self,
        port: u8,
        register: usize,
        mask: u32,
        wanted: u32,
        wait: &mut dyn Pause,
    ) -> Result<(), StorageError> {
        while self.port_read(port, register) & mask != wanted {
            if !wait.wait() {
                return Err(StorageError::Timeout);
            }
        }
        Ok(())
    }

    /// Stops a port's command list, after which the controller reads and writes nothing for it.
    fn stop(&mut self, port: u8, wait: &mut dyn Pause) -> Result<(), StorageError> {
        let command = self.port_read(port, reg::PX_CMD);
        self.port_write(port, reg::PX_CMD, command & !CMD_START);
        wait.begin();
        self.port_until(port, reg::PX_CMD, CMD_LIST_RUNNING, 0, wait)
    }

    /// Starts it again, with what it had to say about the last command cleared.
    fn go(&mut self, port: u8) {
        self.port_write(port, reg::PX_SERR, u32::MAX);
        self.port_write(port, reg::PX_IS, u32::MAX);
        self.regs.write(reg::IS, 1 << port);
        let command = self.port_read(port, reg::PX_CMD);
        self.port_write(port, reg::PX_CMD, command | CMD_START);
    }

    /// Resets the controller, takes it out of its legacy mode, and for each port it has, up to
    /// [`MAX_PORTS`], gives it its memory, waits for what's on it, and asks a disk what it is. Its ports
    /// interrupt if `interrupts`. `wait` says whether to go on waiting, each time something hasn't happened yet.
    pub fn start(&mut self, interrupts: bool, wait: &mut dyn Pause) -> Result<(), StorageError> {
        self.started = false;
        self.drives = [None; MAX_PORTS];
        self.regs.write(reg::GHC, GHC_AHCI);
        self.regs.write(reg::GHC, GHC_AHCI | GHC_RESET);
        wait.begin();
        while self.regs.read(reg::GHC) & GHC_RESET != 0 {
            if !wait.wait() {
                return Err(StorageError::Timeout);
            }
        }
        // A reset takes back whatever a port wouldn't give up.
        self.stuck = None;
        self.down = 0;
        self.regs.write(reg::GHC, GHC_AHCI);
        self.version = self.regs.read(reg::VS);
        let base = self.memory.base();
        // Without 64-bit addresses the upper halves aren't there to be written.
        if base + MEMORY as u64 > 1 << 32 && self.regs.read(reg::CAP) & CAP_64_BIT == 0 {
            return Err(StorageError::Unsupported);
        }
        let implemented = self.regs.read(reg::PI);
        for port in (0..MAX_PORTS as u8).filter(|port| implemented & 1 << port != 0) {
            self.drives[usize::from(port)] = self.start_port(port, wait)?;
        }
        for port in 0..MAX_PORTS as u8 {
            if let Some(Drive { kind: Kind::Disk, .. }) = self.drives[usize::from(port)] {
                // One that won't say what it is is listed as what it is, a disk of no size, and never used.
                if let Ok(drive) = self.identify(port, wait) {
                    self.drives[usize::from(port)] = Some(drive);
                }
            }
        }
        if interrupts {
            for port in 0..MAX_PORTS as u8 {
                if self.drives[usize::from(port)].is_some() {
                    self.port_write(port, reg::PX_IE, IS_D2H | IS_PIO_SETUP | IS_ERRORS);
                }
            }
            self.regs.write(reg::IS, u32::MAX);
            self.regs.write(reg::GHC, GHC_AHCI | GHC_INTERRUPTS);
        }
        self.started = true;
        Ok(())
    }

    fn start_port(&mut self, port: u8, wait: &mut dyn Pause) -> Result<Option<Drive>, StorageError> {
        // Idle first: neither engine running, which after a reset they shouldn't be.
        let command = self.port_read(port, reg::PX_CMD);
        self.port_write(port, reg::PX_CMD, command & !(CMD_START | CMD_FIS_RECEIVE));
        wait.begin();
        self.port_until(port, reg::PX_CMD, CMD_LIST_RUNNING | CMD_FIS_RUNNING, 0, wait)?;
        let at = self.memory.base() + (usize::from(port) * layout::PORT) as u64;
        for offset in (0..layout::PORT).step_by(4) {
            self.memory.store32(usize::from(port) * layout::PORT + offset, 0);
        }
        self.port_write(port, reg::PX_CLB, (at + layout::LIST as u64) as u32);
        self.port_write(port, reg::PX_CLBU, ((at + layout::LIST as u64) >> 32) as u32);
        self.port_write(port, reg::PX_FB, (at + layout::RECEIVED as u64) as u32);
        self.port_write(port, reg::PX_FBU, ((at + layout::RECEIVED as u64) >> 32) as u32);
        self.port_write(port, reg::PX_IE, 0);
        self.port_write(port, reg::PX_SERR, u32::MAX);
        self.port_write(port, reg::PX_IS, u32::MAX);
        self.memory.barrier();
        let command = self.port_read(port, reg::PX_CMD);
        self.port_write(
            port,
            reg::PX_CMD,
            command | CMD_FIS_RECEIVE | CMD_POWER_ON | CMD_SPIN_UP,
        );
        match self.meet(port, wait) {
            Ok(()) => {}
            Err(StorageError::NoDevice) => return Ok(None),
            // Something there that never said what.
            Err(_) => return Ok(Some(Drive::new(port, Kind::Other))),
        }
        let kind = match self.port_read(port, reg::PX_SIG) {
            SIGNATURE_DISK => Kind::Disk,
            SIGNATURE_PACKET => Kind::Packet,
            _ => Kind::Other,
        };
        self.go(port);
        Ok(Some(Drive::new(port, kind)))
    }

    /// Waits for a port's link, if there's anything to have one with, and then for the device's first FIS, with
    /// its signature, which is what it's busy until. `NoDevice` if there's nothing.
    fn meet(&mut self, port: u8, wait: &mut dyn Pause) -> Result<(), StorageError> {
        let mut looks = LINK_MS;
        wait.begin();
        loop {
            match self.port_read(port, reg::PX_SSTS) & DET_MASK {
                DET_ESTABLISHED => break,
                // Nothing yet, which is also how a link that's about to come up starts.
                0 if looks != 0 => {
                    looks -= 1;
                    wait.pause_ms(1);
                }
                0 => return Err(StorageError::NoDevice),
                _ if !wait.wait() => return Err(StorageError::NoDevice),
                _ => {}
            }
        }
        // The link's coming up is an error of its own there, and while it says so the first FIS isn't taken.
        self.port_write(port, reg::PX_SERR, u32::MAX);
        wait.begin();
        self.port_until(port, reg::PX_TFD, TFD_BUSY | TFD_DATA_REQUEST, 0, wait)
    }

    /// Resets what's on a stopped port by its link, a COMRESET, so that it lets go of whatever it was at, and
    /// waits for it to come back.
    fn reset_device(&mut self, port: u8, wait: &mut dyn Pause) -> Result<(), StorageError> {
        let control = self.port_read(port, reg::PX_SCTL) & !DET_MASK;
        self.port_write(port, reg::PX_SCTL, control | DET_INITIALIZE);
        // Long enough for one to have been sent whole.
        wait.pause_ms(1);
        self.port_write(port, reg::PX_SCTL, control);
        self.meet(port, wait)
    }

    fn identify(&mut self, port: u8, wait: &mut dyn Pause) -> Result<Drive, StorageError> {
        self.issue(
            port,
            Command {
                command: ata::IDENTIFY,
                ..Command::default()
            },
            Data::In(SECTOR_SIZE),
            wait,
        )?;
        let mut data = [0; SECTOR_SIZE];
        self.memory.read(layout::DATA, &mut data);
        identify(port, &data)
    }

    /// The controller's AHCI version, as its VS register has it.
    pub fn version(&self) -> u32 {
        self.version
    }

    /// What's on each port that has anything, in port order.
    pub fn drives(&self) -> impl Iterator<Item = Drive> + '_ {
        self.drives.iter().flatten().copied()
    }

    pub fn drive(&self, port: u8) -> Option<Drive> {
        self.drives.get(usize::from(port)).copied().flatten()
    }

    /// Ports stopped after a command failed or was given up on.
    pub fn recoveries(&self) -> u32 {
        self.recoveries
    }

    /// Whether a port's device was reset and hasn't come back yet.
    pub fn is_down(&self, port: u8) -> bool {
        self.down.checked_shr(u32::from(port)).unwrap_or(0) & 1 != 0
    }

    /// Whether a port that wouldn't stop still holds everything up.
    pub fn waiting_on_stuck(&self) -> bool {
        self.stuck.is_some()
    }

    /// Stops a port and starts it again, so that the controller's done with the table and the buffer. If it
    /// won't stop they're still its, and it's remembered as stuck. Between the two its device is reset if it's
    /// still at something: at a command it was `given_up` on, or by its status.
    fn recover(&mut self, port: u8, given_up: bool, wait: &mut dyn Pause) -> Result<(), StorageError> {
        if let Err(error) = self.stop(port, wait) {
            self.stuck = Some(port);
            return Err(error);
        }
        self.stuck = None;
        self.recoveries += 1;
        if given_up || self.port_read(port, reg::PX_TFD) & (TFD_BUSY | TFD_DATA_REQUEST) != 0 {
            self.down |= 1 << port;
            return self.bring_back(port, wait);
        }
        self.go(port);
        Ok(())
    }

    /// Resets the device on a port that's down, and starts the port if the device comes back.
    fn bring_back(&mut self, port: u8, wait: &mut dyn Pause) -> Result<(), StorageError> {
        self.reset_device(port, wait)?;
        self.down &= !(1 << port);
        self.go(port);
        Ok(())
    }

    /// Before anything's put in the table or the buffer: a port that wouldn't stop has to have by now. It's one
    /// whose command was given up on.
    fn settle(&mut self, wait: &mut dyn Pause) -> Result<(), StorageError> {
        match self.stuck {
            Some(port) => self.recover(port, true, wait),
            None => Ok(()),
        }
    }

    /// Sends one command to a port and waits for it, with a time of its own.
    fn issue(&mut self, port: u8, command: Command, data: Data, wait: &mut dyn Pause) -> Result<(), StorageError> {
        self.settle(wait)?;
        if self.is_down(port) {
            self.bring_back(port, wait)?;
        }
        let (length, write) = match data {
            Data::None => (0, false),
            Data::In(length) => (length, false),
            Data::Out(length) => (length, true),
        };
        let base = self.memory.base();
        self.memory.write(layout::TABLE, &command.fis());
        if length != 0 {
            let buffer = base + layout::DATA as u64;
            let prd = layout::TABLE + layout::TABLE_PRDT;
            self.memory.store32(prd, buffer as u32);
            self.memory.store32(prd + 4, (buffer >> 32) as u32);
            self.memory.store32(prd + 8, 0);
            // One less than how many bytes, which are an even number of them.
            self.memory.store32(prd + 12, length as u32 - 1);
        }
        let header = usize::from(port) * layout::PORT + layout::LIST;
        let entries = u32::from(length != 0);
        self.memory.store32(
            header,
            FIS_LENGTH | if write { HEADER_WRITE } else { 0 } | entries << 16,
        );
        // How many bytes went, which the controller counts up from nothing.
        self.memory.store32(header + 4, 0);
        let table = base + layout::TABLE as u64;
        self.memory.store32(header + 8, table as u32);
        self.memory.store32(header + 12, (table >> 32) as u32);
        // What it said of the last command isn't about this one: the port's own status first, then the
        // controller's bit for the port, which stays as long as the port has anything to say.
        self.port_write(port, reg::PX_IS, u32::MAX);
        self.regs.write(reg::IS, 1 << port);
        self.memory.barrier();
        wait.begin();
        self.port_write(port, reg::PX_CI, 1);
        loop {
            let status = self.port_read(port, reg::PX_IS);
            if status & IS_ERRORS != 0 {
                // A port stops at an error, with the command still in CI, and has to be started again.
                self.recover(port, false, wait)?;
                return Err(StorageError::Device);
            }
            if self.port_read(port, reg::PX_CI) & 1 == 0 {
                break;
            }
            if !wait.wait() {
                // Whether or not it gives the buffer back, the command's time is up.
                let _ = self.recover(port, true, wait);
                return Err(StorageError::Timeout);
            }
        }
        self.memory.barrier();
        if self.memory.load32(header + 4) as usize != length {
            // It says it's done, having moved less than it was asked to.
            return Err(StorageError::Device);
        }
        Ok(())
    }

    fn usable(&self, port: u8, sector: u64, length: usize) -> Result<Drive, StorageError> {
        if !self.started {
            return Err(StorageError::NoDevice);
        }
        let drive = self.drive(port).ok_or(StorageError::NoDevice)?;
        if drive.kind != Kind::Disk || drive.sector_size as usize != SECTOR_SIZE || drive.sectors == 0 {
            return Err(StorageError::Unsupported);
        }
        super::check_sectors(sector, length, drive.sectors)?;
        Ok(drive)
    }

    /// Reads whole sectors of the disk on a port.
    pub fn read(&mut self, port: u8, sector: u64, buffer: &mut [u8], wait: &mut dyn Pause) -> Result<(), StorageError> {
        self.usable(port, sector, buffer.len())?;
        for (index, piece) in buffer.chunks_mut(DATA_SIZE).enumerate() {
            let command = Command {
                command: ata::READ_DMA_EXT,
                lba: sector + (index * DATA_SIZE / SECTOR_SIZE) as u64,
                count: (piece.len() / SECTOR_SIZE) as u16,
            };
            self.issue(port, command, Data::In(piece.len()), wait)?;
            self.memory.read(layout::DATA, piece);
        }
        Ok(())
    }

    /// Writes whole sectors.
    pub fn write(&mut self, port: u8, sector: u64, data: &[u8], wait: &mut dyn Pause) -> Result<(), StorageError> {
        self.usable(port, sector, data.len())?;
        for (index, piece) in data.chunks(DATA_SIZE).enumerate() {
            // Not a byte of the buffer touched while a port that wouldn't stop might still read it.
            self.settle(wait)?;
            self.memory.write(layout::DATA, piece);
            let command = Command {
                command: ata::WRITE_DMA_EXT,
                lba: sector + (index * DATA_SIZE / SECTOR_SIZE) as u64,
                count: (piece.len() / SECTOR_SIZE) as u16,
            };
            self.issue(port, command, Data::Out(piece.len()), wait)?;
        }
        Ok(())
    }

    /// Has what's been written reach the medium.
    pub fn flush(&mut self, port: u8, wait: &mut dyn Pause) -> Result<(), StorageError> {
        self.usable(port, 0, 0)?;
        self.issue(
            port,
            Command {
                command: ata::FLUSH_CACHE_EXT,
                ..Command::default()
            },
            Data::None,
            wait,
        )
    }
}

#[cfg(test)]
#[path = "ahci_tests.rs"]
mod tests;
