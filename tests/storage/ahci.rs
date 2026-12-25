//! q35's own AHCI controller, QEMU's `ich9-ahci`: on port 0 a disk holding a FAT filesystem the host's
//! mkfs.fat made and mtools put a file on, on port 1 a null disk of 16 MiB that reads as zeros, and on port 2
//! an empty CD-ROM drive. What's written to port 0 is checked by mtools and fsck.fat after the run. It's run
//! by MSI and with no interrupt, as each target's overlay says, and each has to have got what it asked for.
#![no_std]
#![no_main]

extern crate alloc;

use alloc::format;
use alloc::vec;
use alloc::vec::Vec;
use hermes::fs;
use hermes::storage::ahci::{self, Kind, Mode};
use hermes::storage::{BlockDevice, SECTOR_SIZE, StorageError};

/// What this target's overlay asked for. The driver makes do with none when it can't have MSI, which a run that
/// asked for MSI mustn't pass for.
const POLLED: bool = matches!(hermes_dt::labels::ahci0::INTERRUPT_MODE.as_bytes(), b"none");

/// Bytes that are different for each seed: the seed goes in before the multiplication, as added after it
/// only the lowest byte would change, and it's the highest that's taken.
fn pattern(seed: u32, bytes: usize) -> Vec<u8> {
    (0..bytes as u32)
        .map(|i| {
            (i ^ seed.wrapping_mul(0x9e37_79b9))
                .wrapping_mul(2_654_435_761)
                .to_le_bytes()[3]
        })
        .collect()
}

hermes::ktest! {
    fn the_controller_and_whats_on_its_ports_are_found() {
        // QEMU's says AHCI 1.0.
        assert_eq!(ahci::version(), Ok(0x0001_0000));
        let drives = ahci::drives().unwrap();
        let summary: Vec<(u8, Kind, u64, u32)> =
            drives.iter().map(|drive| (drive.port, drive.kind, drive.sectors, drive.sector_size)).collect();
        assert_eq!(
            summary,
            vec![
                (0, Kind::Disk, 64 * 2048, 512),
                (1, Kind::Disk, 16 * 2048, 512),
                (2, Kind::Packet, 0, 0),
            ]
        );
    }

    fn a_disk_says_what_it_is() {
        let drive = ahci::drives().unwrap()[0];
        assert_eq!(&drive.serial[..11], b"hermes-sata");
        assert_eq!(&drive.serial[11..], b"         ");
        assert_eq!(&drive.model[..11], b"HERMES-DISK");
        // QEMU's disks queue 32 commands, of which one at a time is sent, unqueued.
        assert_eq!(drive.queue_depth, 32);
        assert_eq!(ahci::disk(0).unwrap().sector_count(), 64 * 2048);
        assert_eq!(ahci::disk(2).err(), Some(StorageError::Unsupported));
        assert_eq!(ahci::disk(3).err(), Some(StorageError::NoDevice));
        assert_eq!(ahci::disk(40).err(), Some(StorageError::NoDevice));
    }

    fn its_interrupt_is_what_wakes_a_wait() {
        let before = ahci::interrupts();
        let mut sector = [0; SECTOR_SIZE];
        let mut disk = ahci::disk(0).unwrap();
        for _ in 0..20 {
            disk.read(0, &mut sector).unwrap();
        }
        let after = ahci::interrupts();
        assert_eq!(after.mode, Some(if POLLED { Mode::None } else { Mode::Msi }));
        if POLLED {
            assert!(!after.connected);
            assert_eq!(after.count, before.count);
            assert_eq!(after.wakes, before.wakes);
        } else {
            assert!(after.connected, "its interrupt should be connected");
            assert!(after.count > before.count);
            // A wait ended by the interrupt's semaphore, not by its tick running out: that the handler ran
            // isn't enough, as a tick's poll finds the command done anyway.
            assert!(after.wakes > before.wakes, "no wait was woken by the interrupt");
        }
    }

    fn every_size_up_to_and_past_the_buffer_reads_back() {
        let mut disk = ahci::disk(0).unwrap();
        let start = disk.sector_count() - 400;
        let mut original = vec![0; 300 * SECTOR_SIZE];
        disk.read(start, &mut original).unwrap();
        // Up to 128 sectors is one command, and more is several.
        for sectors in [1usize, 2, 7, 8, 9, 127, 128, 129, 300] {
            let data = pattern(sectors as u32, sectors * SECTOR_SIZE);
            disk.write(start, &data).unwrap();
            let mut back = vec![0; data.len()];
            disk.read(start, &mut back).unwrap();
            assert_eq!(back, data, "{sectors} sectors");
            let mut piece = [0; SECTOR_SIZE];
            for (index, expected) in data.chunks(SECTOR_SIZE).enumerate().step_by(7) {
                disk.read(start + index as u64, &mut piece).unwrap();
                assert_eq!(piece[..], *expected, "{sectors} sectors, sector {index}");
            }
        }
        disk.write(start, &original).unwrap();
        disk.flush().unwrap();
    }

    fn the_end_of_a_disk_is_where_it_is() {
        let mut disk = ahci::disk(0).unwrap();
        let count = disk.sector_count();
        let mut buffer = [0; 2 * SECTOR_SIZE];
        assert_eq!(disk.read(count, &mut buffer[..SECTOR_SIZE]), Err(StorageError::OutOfRange));
        assert_eq!(disk.read(count - 1, &mut buffer), Err(StorageError::OutOfRange));
        assert_eq!(disk.write(count, &buffer[..SECTOR_SIZE]), Err(StorageError::OutOfRange));
        assert_eq!(disk.read(0, &mut buffer[..100]), Err(StorageError::Misaligned));
        disk.read(count - 1, &mut buffer[..SECTOR_SIZE]).unwrap();
        // None of which the controller was asked, so none of which it failed.
        assert_eq!(ahci::recoveries(), Ok(0));
    }

    fn each_ports_disk_is_its_own() {
        let mut one = ahci::disk(0).unwrap();
        let mut two = ahci::disk(1).unwrap();
        assert_eq!(two.sector_count(), 16 * 2048);
        let mut before = [0; SECTOR_SIZE];
        one.read(1000, &mut before).unwrap();
        two.write(1000, &pattern(7, SECTOR_SIZE)).unwrap();
        let mut back = [0; SECTOR_SIZE];
        one.read(1000, &mut back).unwrap();
        assert_eq!(back, before);
        // A null device keeps nothing, and reads as zeros.
        back.fill(0xff);
        two.read(1000, &mut back).unwrap();
        assert_eq!(back, [0; SECTOR_SIZE]);
        two.flush().unwrap();
        // And past the smaller one's end is past it, though the other goes on.
        assert_eq!(two.read(16 * 2048, &mut back), Err(StorageError::OutOfRange));
        one.read(16 * 2048, &mut back).unwrap();
    }

    fn a_file_from_the_host_can_be_read() {
        fs::mount("sata", ahci::disk(0).unwrap()).unwrap();
        assert_eq!(fs::read("/sata/FROMHOST.TXT").unwrap(), b"from the host\n");
        drop(fs::unmount("sata").unwrap());
    }

    fn files_written_hold_up_for_the_host_to_check() {
        fs::mount("sata", ahci::disk(0).unwrap()).unwrap();
        fs::write("/sata/WRITTEN.TXT", b"written by hermes over sata\n").unwrap();
        fs::create_dir("/sata/DIR").unwrap();
        for index in 0..30 {
            fs::write(&format!("/sata/DIR/F{index}.BIN"), &vec![index as u8; 2000 + index * 100]).unwrap();
        }
        for index in (0..30).step_by(2) {
            fs::remove_file(&format!("/sata/DIR/F{index}.BIN")).unwrap();
        }
        for index in (1..30).step_by(2) {
            assert_eq!(fs::read(&format!("/sata/DIR/F{index}.BIN")).unwrap(), vec![index as u8; 2000 + index * 100]);
        }
        let big = pattern(5, 300_000);
        fs::write("/sata/BIG.BIN", &big).unwrap();
        assert_eq!(fs::read("/sata/BIG.BIN").unwrap(), big);
        drop(fs::unmount("sata").unwrap());
    }

    fn it_all_comes_back_after_a_fresh_look() {
        fs::mount("sata", ahci::disk(0).unwrap()).unwrap();
        assert_eq!(fs::read("/sata/WRITTEN.TXT").unwrap(), b"written by hermes over sata\n");
        assert_eq!(fs::read_dir("/sata/DIR").unwrap().len(), 15);
        drop(fs::unmount("sata").unwrap());
        assert_eq!(ahci::recoveries(), Ok(0));
    }
}

hermes::ktest_main!("ahci");
