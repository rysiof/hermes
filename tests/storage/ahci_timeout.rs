//! A disk on q35's own AHCI controller that takes longer over a command than `AHCI_REQUEST_TIMEOUT`, a second
//! here: QEMU's throttling, turned on from outside by QMP, holds a read back for several. The driver's own clock
//! has to give it up, and then the disk's as good as before: which on QEMU's controller, that goes on with a
//! transfer whose port's been stopped, it's only if it was reset.
#![no_std]
#![no_main]

extern crate alloc;

use alloc::vec;
use hermes::storage::ahci;
use hermes::storage::{BlockDevice, SECTOR_SIZE, StorageError};
use hermes::time;

const TIMEOUT_MS: u64 = hermes_config::AHCI_REQUEST_TIMEOUT as u64 * 1000;
/// Bytes a second: a read of 64 KiB is let go at once, and what's next then waits four seconds for its turn.
const SLOWLY: u32 = 16 * 1024;

fn throttle(bytes_per_second: u32) {
    hermes::test::bench(
        "qmp",
        format_args!(
            r#"{{"execute": "block_set_io_throttle", "arguments": {{"device": "disk0", "bps": {bytes_per_second}, "bps_rd": 0, "bps_wr": 0, "iops": 0, "iops_rd": 0, "iops_wr": 0}}}}"#
        ),
    );
}

hermes::ktest! {
    fn a_read_that_takes_too_long_is_given_up_on_and_the_next_one_works() {
        let mut disk = ahci::disk(0).unwrap();
        disk.write(100, &[0x11; SECTOR_SIZE]).unwrap();
        disk.write(101, &[0x22; SECTOR_SIZE]).unwrap();
        disk.flush().unwrap();
        for round in 1..=2 {
            throttle(SLOWLY);
            disk.read(0, &mut vec![0; 128 * SECTOR_SIZE]).unwrap();
            let before = time::uptime_millis();
            let mut sector = [0xee; SECTOR_SIZE];
            assert_eq!(disk.read(100, &mut sector), Err(StorageError::Timeout));
            let took = time::uptime_millis() - before;
            assert!(took >= TIMEOUT_MS, "given up on after {took} ms");
            assert_eq!(sector, [0xee; SECTOR_SIZE]);
            // Without a reset the disk would still be at the last one, and this one would be passed over, or
            // have the last one's data for its own.
            disk.read(101, &mut sector).unwrap();
            assert_eq!(sector, [0x22; SECTOR_SIZE]);
            assert_eq!(ahci::recoveries(), Ok(round));
            throttle(0);
            disk.read(100, &mut sector).unwrap();
            assert_eq!(sector, [0x11; SECTOR_SIZE]);
        }
    }
}

hermes::ktest_main!("ahci_timeout");
