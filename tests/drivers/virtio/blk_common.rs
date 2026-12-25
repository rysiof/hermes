// A real virtio disk, holding a filesystem the host's tools made. Each case stands alone: nothing
// is left mounted between them, and they can come in any order.

extern crate alloc;

use alloc::format;
use alloc::vec;
use alloc::vec::Vec;
use hermes::fs;
use hermes::storage::{self, BlockDevice, SECTOR_SIZE, StorageError};
use hermes_drivers::storage::virtio_blk::VirtioDisk;
use hermes_drivers::virtio::claims;

fn open() -> VirtioDisk {
    storage::virtio_disk("virtio_blk0").unwrap()
}

/// Reads a sector count too large for one request, to compare against the same read in pieces.
const MANY: usize = 70;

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
    fn it_is_on_the_transport_this_test_asked_for() {
        assert!(hermes::device::get("virtio_blk0").unwrap().is_ready());
        assert_eq!(claims(), EXPECTED_CLAIMS);
    }

    fn the_disk_has_its_real_size() {
        assert_eq!(open().sector_count(), SECTORS);
    }

    fn only_one_can_be_open() {
        let disk = open();
        assert_eq!(storage::virtio_disk("virtio_blk0").err(), Some(StorageError::Busy));
        drop(disk);
        open();
    }

    fn what_is_written_is_read_back() {
        let mut disk = open();
        let last = disk.sector_count() - 1;
        let mut original = [0; SECTOR_SIZE];
        disk.read(last, &mut original).unwrap();
        let data = pattern(1, SECTOR_SIZE);
        disk.write(last, &data).unwrap();
        let mut back = [0; SECTOR_SIZE];
        disk.read(last, &mut back).unwrap();
        assert_eq!(back[..], data[..]);
        disk.write(last, &original).unwrap();
    }

    fn the_end_of_the_disk_is_where_it_is() {
        let mut disk = open();
        let count = disk.sector_count();
        let mut buffer = [0; 2 * SECTOR_SIZE];
        assert_eq!(disk.read(count, &mut buffer[..SECTOR_SIZE]), Err(StorageError::OutOfRange));
        assert_eq!(disk.read(count - 1, &mut buffer), Err(StorageError::OutOfRange));
        assert_eq!(disk.write(count, &buffer[..SECTOR_SIZE]), Err(StorageError::OutOfRange));
        assert_eq!(disk.read(0, &mut buffer[..100]), Err(StorageError::Misaligned));
        disk.read(count - 1, &mut buffer[..SECTOR_SIZE]).unwrap();
    }

    fn many_sectors_at_once_are_the_same_as_one_at_a_time() {
        let mut disk = open();
        // Past anything FAT uses, on a disk this size, and put back afterwards.
        let start = disk.sector_count() - 1 - MANY as u64;
        let mut original = vec![0; MANY * SECTOR_SIZE];
        disk.read(start, &mut original).unwrap();

        let data = pattern(2, MANY * SECTOR_SIZE);
        disk.write(start, &data).unwrap();
        let mut piece = [0; SECTOR_SIZE];
        for (index, expected) in data.chunks(SECTOR_SIZE).enumerate() {
            disk.read(start + index as u64, &mut piece).unwrap();
            assert_eq!(piece[..], *expected, "sector {index}");
        }
        let mut whole = vec![0; MANY * SECTOR_SIZE];
        disk.read(start, &mut whole).unwrap();
        assert_eq!(whole, data);
        // One at a time, then all at once, the other way round.
        let data = pattern(3, MANY * SECTOR_SIZE);
        for (index, sector) in data.chunks(SECTOR_SIZE).enumerate() {
            disk.write(start + index as u64, sector).unwrap();
        }
        disk.read(start, &mut whole).unwrap();
        assert_eq!(whole, data);
        disk.write(start, &original).unwrap();
    }

    fn opening_again_starts_clean_and_keeps_the_data() {
        let mut disk = open();
        let last = disk.sector_count() - 2;
        let mut original = [0; SECTOR_SIZE];
        disk.read(last, &mut original).unwrap();
        let data = pattern(4, SECTOR_SIZE);
        disk.write(last, &data).unwrap();
        disk.flush().unwrap();
        drop(disk);
        // Often enough that indexes pass the size of the queue, a device reset each time.
        for _ in 0..20 {
            let mut disk = open();
            let mut back = [0; SECTOR_SIZE];
            for _ in 0..3 {
                disk.read(last, &mut back).unwrap();
                assert_eq!(back[..], data[..]);
            }
        }
        open().write(last, &original).unwrap();
    }

    fn flushing_works() {
        open().flush().unwrap();
    }

    fn a_file_from_the_host_can_be_read() {
        fs::mount("vd", open()).unwrap();
        assert_eq!(fs::read("/vd/FROMHOST.TXT").unwrap(), b"from the host\n");
        drop(fs::unmount("vd").unwrap());
    }

    fn files_written_hold_up_for_the_host_to_check() {
        fs::mount("vd", open()).unwrap();
        fs::write("/vd/WRITTEN.TXT", b"written by hermes\n").unwrap();
        let _ = fs::create_dir("/vd/DIR");
        for index in 0..30 {
            fs::write(&format!("/vd/DIR/F{index}.BIN"), &vec![index as u8; 2000 + index * 100]).unwrap();
        }
        for index in (0..30).step_by(2) {
            fs::remove_file(&format!("/vd/DIR/F{index}.BIN")).unwrap();
        }
        for index in (1..30).step_by(2) {
            assert_eq!(fs::read(&format!("/vd/DIR/F{index}.BIN")).unwrap(), vec![index as u8; 2000 + index * 100]);
        }
        // Bigger than a cluster on any of them, and than one request many times over.
        let big = pattern(5, 300_000);
        fs::write("/vd/BIG.BIN", &big).unwrap();
        assert_eq!(fs::read("/vd/BIG.BIN").unwrap(), big);
        drop(fs::unmount("vd").unwrap());

        // And it all comes back after a fresh look at the disk.
        fs::mount("vd", open()).unwrap();
        assert_eq!(fs::read("/vd/WRITTEN.TXT").unwrap(), b"written by hermes\n");
        assert_eq!(fs::read_dir("/vd/DIR").unwrap().len(), 15);
        assert_eq!(fs::read("/vd/BIG.BIN").unwrap(), big);
        drop(fs::unmount("vd").unwrap());
    }
}

hermes::ktest_main!("virtio_blk");
