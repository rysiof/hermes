//! QEMU's `nvme`, with namespace 1 holding a FAT filesystem the host's mkfs.fat made and mtools put a file
//! on, namespace 2 a null device of 32 MiB that reads as zeros, and namespace 3 one of 4096-byte blocks.
//! What's written to namespace 1 is checked by mtools and fsck.fat after the run.
#![no_std]
#![no_main]

extern crate alloc;

use alloc::format;
use alloc::vec;
use alloc::vec::Vec;
use hermes::fs;
use hermes::storage::nvme::{self, Mode, Namespace};
use hermes::storage::{BlockDevice, SECTOR_SIZE, StorageError};

/// What this target's overlay, or the board's own node, asked for. MSI-X is a message to x86's local APIC, and
/// elsewhere there's INTx.
const ASKED: Mode = match hermes_dt::labels::nvme0::INTERRUPT_MODE.as_bytes() {
    b"none" => Mode::None,
    b"msix" => Mode::MsiX,
    _ => Mode::Intx,
};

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
    fn the_controller_says_what_it_is() {
        let identity = nvme::identity().unwrap();
        assert_eq!(identity.vendor, 0x1b36);
        assert_eq!(&identity.serial[..11], b"hermes-nvme");
        assert_eq!(&identity.model[..14], b"QEMU NVMe Ctrl");
        // QEMU's MDTS is 7, so 512 KiB, more than the buffer's 64 KiB.
        assert_eq!(identity.max_transfer, 512 * 1024);
        assert!(identity.version >= 0x0001_0400);
    }

    fn its_namespaces_are_found_with_their_sizes() {
        assert_eq!(
            nvme::namespaces().unwrap(),
            vec![
                Namespace { id: 1, blocks: 64 * 2048, block_size: 512 },
                Namespace { id: 2, blocks: 32 * 2048, block_size: 512 },
                Namespace { id: 3, blocks: 16 * 256, block_size: 4096 },
            ]
        );
        assert_eq!(nvme::disk(1).unwrap().sector_count(), 64 * 2048);
        assert_eq!(nvme::disk(3).err(), Some(StorageError::Unsupported));
        assert_eq!(nvme::disk(4).err(), Some(StorageError::NoDevice));
    }

    fn its_interrupt_is_what_wakes_a_wait() {
        let before = nvme::interrupts();
        let mut sector = [0; SECTOR_SIZE];
        let mut disk = nvme::disk(1).unwrap();
        for _ in 0..20 {
            disk.read(0, &mut sector).unwrap();
        }
        let after = nvme::interrupts();
        assert_eq!(after.mode, Some(ASKED));
        if ASKED == Mode::None {
            assert!(!after.connected);
            assert_eq!(after.count, before.count);
            assert_eq!(after.wakes, before.wakes);
        } else {
            assert!(after.connected, "its interrupt should be connected");
            assert!(after.count > before.count);
            // A wait ended by the interrupt's semaphore, not by its tick running out: that the handler ran
            // isn't enough, as a tick's poll finds the completion anyway.
            assert!(after.wakes > before.wakes, "no wait was woken by the interrupt");
        }
    }

    fn every_size_round_the_page_boundaries_reads_back() {
        let mut disk = nvme::disk(1).unwrap();
        let start = disk.sector_count() - 400;
        let mut original = vec![0; 300 * SECTOR_SIZE];
        disk.read(start, &mut original).unwrap();
        // One page has PRP1 alone, two PRP2 the second, more a PRP list, and over 128 sectors two commands.
        for sectors in [1usize, 7, 8, 9, 16, 17, 24, 128, 129, 300] {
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

    fn the_end_of_a_namespace_is_where_it_is() {
        let mut disk = nvme::disk(1).unwrap();
        let count = disk.sector_count();
        let mut buffer = [0; 2 * SECTOR_SIZE];
        assert_eq!(disk.read(count, &mut buffer[..SECTOR_SIZE]), Err(StorageError::OutOfRange));
        assert_eq!(disk.read(count - 1, &mut buffer), Err(StorageError::OutOfRange));
        assert_eq!(disk.write(count, &buffer[..SECTOR_SIZE]), Err(StorageError::OutOfRange));
        assert_eq!(disk.read(0, &mut buffer[..100]), Err(StorageError::Misaligned));
        disk.read(count - 1, &mut buffer[..SECTOR_SIZE]).unwrap();
    }

    fn the_queues_go_round_many_times() {
        let mut disk = nvme::disk(1).unwrap();
        let mut sector = [0; SECTOR_SIZE];
        let mut first = [0; SECTOR_SIZE];
        disk.read(0, &mut first).unwrap();
        // Eight entries in the I/O queue pair and sixteen in the admin queue.
        for _ in 0..100 {
            disk.read(0, &mut sector).unwrap();
            assert_eq!(sector, first);
        }
        for _ in 0..40 {
            assert_eq!(nvme::queue_pairs(), Ok((64, 64)));
        }
        assert_eq!(nvme::stale(), Ok(0));
    }

    fn each_namespace_is_its_own() {
        let mut one = nvme::disk(1).unwrap();
        let mut two = nvme::disk(2).unwrap();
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
    }

    fn a_file_from_the_host_can_be_read() {
        fs::mount("nvme", nvme::disk(1).unwrap()).unwrap();
        assert_eq!(fs::read("/nvme/FROMHOST.TXT").unwrap(), b"from the host\n");
        drop(fs::unmount("nvme").unwrap());
    }

    fn files_written_hold_up_for_the_host_to_check() {
        fs::mount("nvme", nvme::disk(1).unwrap()).unwrap();
        fs::write("/nvme/WRITTEN.TXT", b"written by hermes over nvme\n").unwrap();
        fs::create_dir("/nvme/DIR").unwrap();
        for index in 0..30 {
            fs::write(&format!("/nvme/DIR/F{index}.BIN"), &vec![index as u8; 2000 + index * 100]).unwrap();
        }
        for index in (0..30).step_by(2) {
            fs::remove_file(&format!("/nvme/DIR/F{index}.BIN")).unwrap();
        }
        for index in (1..30).step_by(2) {
            assert_eq!(fs::read(&format!("/nvme/DIR/F{index}.BIN")).unwrap(), vec![index as u8; 2000 + index * 100]);
        }
        let big = pattern(5, 300_000);
        fs::write("/nvme/BIG.BIN", &big).unwrap();
        assert_eq!(fs::read("/nvme/BIG.BIN").unwrap(), big);
        drop(fs::unmount("nvme").unwrap());
    }

    fn it_all_comes_back_after_a_fresh_look() {
        fs::mount("nvme", nvme::disk(1).unwrap()).unwrap();
        assert_eq!(fs::read("/nvme/WRITTEN.TXT").unwrap(), b"written by hermes over nvme\n");
        assert_eq!(fs::read_dir("/nvme/DIR").unwrap().len(), 15);
        drop(fs::unmount("nvme").unwrap());
    }
}

hermes::ktest_main!("nvme");
