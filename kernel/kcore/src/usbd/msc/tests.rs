//! The disk against the host side's own Bulk-Only Transport, over the virtual bus, in each of section 6.7's
//! cases that a host can be made to ask for.

use super::*;
use crate::usb::enumerate::{self, Class as HostClass};
use crate::usb::msc::{Bot, Data as HostData, Status};
use crate::usb::{Pipes, Speed, UsbError};
use crate::usbd::host::{DirectHost, VirtualHost};
use crate::usbd::{Device, Identity};
use std::vec;
use std::vec::Vec;

const BLOCKS: usize = 64;

struct Bench {
    device: Device,
    msc: Msc<RamDisk<BLOCKS>>,
    toggles: [u16; 2],
    bot: Bot,
}

impl Bench {
    fn new(speed: Speed, read_only: bool) -> Self {
        let mut disk = RamDisk::new();
        disk.read_only = read_only;
        let mut msc = Msc::new(disk, *b"Hermes  ", *b"RAM disk        ");
        let device = Device::new(Identity::zephyr(4, "Disk"), speed, &mut [&mut msc]).unwrap();
        let mut bench = Self {
            device,
            msc,
            toggles: [0; 2],
            bot: Bot::new(0, 0, 0),
        };
        let info = bench.host(|host| {
            host.attach(1)?;
            let info = enumerate::describe(host)?;
            host.configure(1)?;
            Ok::<_, UsbError>(info)
        });
        let HostClass::MassStorage {
            interface,
            bulk_in,
            bulk_out,
        } = enumerate::classify(&info.unwrap())
        else {
            panic!("not a disk");
        };
        bench.bot = Bot::new(interface, bulk_in, bulk_out);
        bench
    }

    fn host<R>(&mut self, f: impl FnOnce(&mut DirectHost<'_, '_, fn()>) -> R) -> R {
        let mut classes: [&mut dyn Class; 1] = [&mut self.msc];
        let mut host = VirtualHost::new(&mut self.device, &mut classes, (|| {}) as fn(), 2).with_toggles(self.toggles);
        let result = f(&mut host);
        self.toggles = host.toggles();
        result
    }

    fn bot<R>(&mut self, f: impl FnOnce(&mut Bot, &mut DirectHost<'_, '_, fn()>) -> R) -> R {
        let mut bot = self.bot;
        let result = self.host(|host| f(&mut bot, host));
        self.bot = bot;
        result
    }

    fn command(&mut self, cdb: &[u8], data: HostData<'_>) -> Result<Status, UsbError> {
        self.bot(|bot, host| bot.command(host, cdb, data))
    }
}

trait Bytes {
    fn bytes(&self, first: usize, count: usize) -> Vec<u8>;
}

impl Bytes for RamDisk<BLOCKS> {
    fn bytes(&self, first: usize, count: usize) -> Vec<u8> {
        (first..first + count)
            .flat_map(|block| self.block(block).to_vec())
            .collect()
    }
}

fn pattern(length: usize, seed: u8) -> Vec<u8> {
    (0..length)
        .map(|at| (at as u8).wrapping_mul(7).wrapping_add(seed))
        .collect()
}

#[test]
fn the_host_starts_writes_and_reads_the_disk() {
    for speed in [Speed::Full, Speed::High] {
        let mut bench = Bench::new(speed, false);
        let inquiry = bench.bot(|bot, host| bot.start(host)).unwrap();
        assert_eq!((inquiry.peripheral_type, inquiry.removable), (0, true));
        assert_eq!(&inquiry.vendor, b"Hermes  ");
        assert_eq!((bench.bot.blocks, bench.bot.block_size), (BLOCKS as u64, 512));
        let data = pattern(3 * BLOCK, 1);
        bench.bot(|bot, host| bot.write(host, 5, &data)).unwrap();
        assert_eq!(bench.msc.lun().bytes(5, 3), data);
        let mut back = vec![0u8; 4 * BLOCK];
        bench.bot(|bot, host| bot.read(host, 4, &mut back)).unwrap();
        assert_eq!(&back[BLOCK..], &data[..]);
        assert!(back[..BLOCK].iter().all(|&byte| byte == 0));
        // The last block and no further.
        let mut last = vec![0u8; BLOCK];
        bench
            .bot(|bot, host| bot.read(host, BLOCKS as u64 - 1, &mut last))
            .unwrap();
    }
}

#[test]
fn what_cannot_be_done_fails_with_a_reason() {
    let mut bench = Bench::new(Speed::High, false);
    bench.bot(|bot, host| bot.start(host)).unwrap();
    // A read past the end.
    let mut buffer = vec![0u8; 2 * BLOCK];
    let cdb = [READ_10, 0, 0, 0, 0, BLOCKS as u8 - 1, 0, 0, 2, 0];
    assert_eq!(bench.command(&cdb, HostData::In(&mut buffer)), Ok(Status::Failed));
    let sense = bench.bot(|bot, host| bot.request_sense(host)).unwrap();
    assert_eq!((sense.key, sense.code), (ILLEGAL_REQUEST, LBA_OUT_OF_RANGE));
    // Sense is cleared by the next command.
    bench
        .command(&[TEST_UNIT_READY, 0, 0, 0, 0, 0], HostData::None)
        .unwrap();
    let sense = bench.bot(|bot, host| bot.request_sense(host)).unwrap();
    assert_eq!(sense.key, NO_SENSE);
    // A command it doesn't know.
    assert_eq!(
        bench.command(&[0x02, 0, 0, 0, 0, 0], HostData::None),
        Ok(Status::Failed)
    );
    let sense = bench.bot(|bot, host| bot.request_sense(host)).unwrap();
    assert_eq!((sense.key, sense.code), (ILLEGAL_REQUEST, INVALID_COMMAND));
    // Vital product data it doesn't keep.
    let mut page = [0u8; 36];
    assert_eq!(
        bench.command(&[INQUIRY, 1, 0x80, 0, 36, 0], HostData::In(&mut page)),
        Ok(Status::Failed)
    );
}

#[test]
fn a_write_protected_disk_refuses_writes() {
    let mut bench = Bench::new(Speed::High, true);
    bench.bot(|bot, host| bot.start(host)).unwrap();
    let mut mode = [0u8; 4];
    let cdb = [MODE_SENSE_6, 0, 0x3f, 0, 4, 0];
    assert_eq!(
        bench.command(&cdb, HostData::In(&mut mode)),
        Ok(Status::Passed { residue: 0 })
    );
    assert_eq!(mode[2], 0x80);
    let cdb = [WRITE_10, 0, 0, 0, 0, 0, 0, 0, 1, 0];
    assert_eq!(bench.command(&cdb, HostData::Out(&[1; BLOCK])), Ok(Status::Failed));
    let sense = bench.bot(|bot, host| bot.request_sense(host)).unwrap();
    assert_eq!((sense.key, sense.code), (DATA_PROTECT, WRITE_PROTECTED));
    assert!(bench.msc.lun().bytes(0, BLOCKS).iter().all(|&byte| byte == 0));
}

#[test]
fn less_than_the_host_expects_is_said_in_the_residue() {
    let mut bench = Bench::new(Speed::High, false);
    // Case 5, ending short: 36 bytes of INQUIRY when 64 were expected.
    let mut buffer = vec![0u8; 1024];
    let cdb = [INQUIRY, 0, 0, 0, 36, 0];
    assert_eq!(
        bench.command(&cdb, HostData::In(&mut buffer[..64])),
        Ok(Status::Passed { residue: 28 })
    );
    // Case 5, in whole packets: a block when two were expected, so the IN endpoint halts before the CSW.
    let cdb = [READ_10, 0, 0, 0, 0, 0, 0, 0, 1, 0];
    assert_eq!(
        bench.command(&cdb, HostData::In(&mut buffer)),
        Ok(Status::Passed { residue: 512 })
    );
    // Case 4: data expected, none meant.
    let cdb = [TEST_UNIT_READY, 0, 0, 0, 0, 0];
    assert_eq!(
        bench.command(&cdb, HostData::In(&mut buffer[..64])),
        Ok(Status::Passed { residue: 64 })
    );
    // Case 9: data sent, none taken: the OUT endpoint halts.
    assert_eq!(
        bench.command(&cdb, HostData::Out(&[0; 64])),
        Ok(Status::Passed { residue: 64 })
    );
    // Case 11: more sent than the command takes: what's past it is let go.
    let data = pattern(2 * BLOCK, 3);
    let cdb = [WRITE_10, 0, 0, 0, 0, 2, 0, 0, 1, 0];
    assert_eq!(
        bench.command(&cdb, HostData::Out(&data)),
        Ok(Status::Passed { residue: 512 })
    );
    assert_eq!(bench.msc.lun().bytes(2, 1), &data[..BLOCK]);
    assert!(bench.msc.lun().bytes(3, 1).iter().all(|&byte| byte == 0));
    // And it's all still in step.
    bench.bot(|bot, host| bot.start(host)).unwrap();
}

#[test]
fn more_than_the_host_expects_is_a_phase_error() {
    let mut bench = Bench::new(Speed::High, false);
    bench.bot(|bot, host| bot.start(host)).unwrap();
    // Case 2: nothing expected, a block meant. The host recovers by resetting the device.
    let cdb = [READ_10, 0, 0, 0, 0, 0, 0, 0, 1, 0];
    assert_eq!(bench.command(&cdb, HostData::None), Err(UsbError::Protocol));
    // Case 7: less expected than meant.
    let mut buffer = vec![0u8; 512];
    let cdb = [READ_10, 0, 0, 0, 0, 0, 0, 0, 2, 0];
    assert_eq!(bench.command(&cdb, HostData::In(&mut buffer)), Err(UsbError::Protocol));
    // Case 8: the host sends what the device would send.
    let cdb = [INQUIRY, 0, 0, 0, 36, 0];
    assert_eq!(bench.command(&cdb, HostData::Out(&[0; 36])), Err(UsbError::Protocol));
    // Case 13: less sent than the write wants.
    let cdb = [WRITE_10, 0, 0, 0, 0, 0, 0, 0, 2, 0];
    assert_eq!(bench.command(&cdb, HostData::Out(&[9; 512])), Err(UsbError::Protocol));
    // After each, reset recovery put it back in step.
    bench.bot(|bot, host| bot.start(host)).unwrap();
    let mut back = vec![0u8; BLOCK];
    bench.bot(|bot, host| bot.read(host, 0, &mut back)).unwrap();
}

#[test]
fn a_cbw_that_is_not_one_halts_both_until_reset_recovery() {
    let mut bench = Bench::new(Speed::High, false);
    let (bulk_in, bulk_out) = (bench.bot.bulk_in, bench.bot.bulk_out);
    let mut cbw = [0u8; CBW_LENGTH];
    cbw[..4].copy_from_slice(&CBW_SIGNATURE.to_le_bytes());
    cbw[14] = 6;
    // One byte short.
    assert_eq!(
        bench.host(|host| host.bulk_out(bulk_out, &cbw[..30])),
        Err(UsbError::Stall)
    );
    assert!(bench.msc.needs_reset());
    let mut csw = [0u8; CSW_LENGTH];
    assert_eq!(bench.host(|host| host.bulk_in(bulk_in, &mut csw)), Err(UsbError::Stall));
    // Clearing the halts alone isn't enough.
    bench.host(|host| host.clear_halt(bulk_in)).unwrap();
    bench.host(|host| host.clear_halt(bulk_out)).unwrap();
    assert_eq!(bench.host(|host| host.bulk_in(bulk_in, &mut csw)), Err(UsbError::Stall));
    assert_eq!(bench.host(|host| host.bulk_out(bulk_out, &cbw)), Err(UsbError::Stall));
    bench.bot(|bot, host| bot.reset_recovery(host)).unwrap();
    assert!(!bench.msc.needs_reset());
    bench.bot(|bot, host| bot.start(host)).unwrap();
    // The wrong signature, a LUN that isn't there, a command block too long: each the same.
    for (at, value) in [(0, 0), (13, 1), (14, 17)] {
        let mut bad = [0u8; CBW_LENGTH];
        bad[..4].copy_from_slice(&CBW_SIGNATURE.to_le_bytes());
        bad[14] = 6;
        bad[at] = value;
        assert_eq!(bench.host(|host| host.bulk_out(bulk_out, &bad)), Err(UsbError::Stall));
        assert!(bench.msc.needs_reset());
        bench.bot(|bot, host| bot.reset_recovery(host)).unwrap();
    }
}

#[test]
fn class_requests() {
    let mut bench = Bench::new(Speed::High, false);
    let mut lun = [0xffu8; 1];
    let get_max_lun = Setup::new(0xa1, GET_MAX_LUN, 0, 0, 1);
    assert_eq!(bench.host(|host| host.control_in(get_max_lun, &mut lun)), Ok(1));
    assert_eq!(lun, [0]);
    let reset = Setup::new(0x21, BULK_ONLY_RESET, 1, 0, 0);
    assert_eq!(bench.host(|host| host.control_out(reset, &[])), Err(UsbError::Stall));
}
