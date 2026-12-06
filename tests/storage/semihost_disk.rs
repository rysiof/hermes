//! A file on the host as a disk, by semihosting, as Zephyr's `zephyr,semihost-disk`: FAT the host's mkfs.fat
//! made in QEMU's directory, read and written here and checked by fsck.fat and mtools after.
#![no_std]
#![no_main]

extern crate alloc;

use alloc::format;
use alloc::vec;
use hermes::fs;
use hermes::storage::semihost_disk;
use hermes::storage::{BlockDevice, SECTOR_SIZE, StorageError};

hermes::ktest! {
    fn the_disk_is_the_size_the_devicetree_says() {
        assert_eq!(semihost_disk::open().unwrap().sector_count(), 32768);
    }

    fn sectors_are_where_they_are_in_the_file() {
        let mut disk = semihost_disk::open().unwrap();
        let mut boot = [0; SECTOR_SIZE];
        disk.read(0, &mut boot).unwrap();
        assert_eq!(boot[510..], [0x55, 0xaa]);
        let last = disk.sector_count() - 1;
        let mut original = [0; 2 * SECTOR_SIZE];
        disk.read(last - 1, &mut original).unwrap();
        let data: [u8; 2 * SECTOR_SIZE] = core::array::from_fn(|i| (i % 249) as u8);
        disk.write(last - 1, &data).unwrap();
        drop(disk);
        let mut disk = semihost_disk::open().unwrap();
        let mut back = [0; 2 * SECTOR_SIZE];
        disk.read(last - 1, &mut back).unwrap();
        assert_eq!(back, data);
        disk.write(last - 1, &original).unwrap();
        assert_eq!(disk.read(last, &mut back), Err(StorageError::OutOfRange));
        assert_eq!(disk.read(0, &mut back[..10]), Err(StorageError::Misaligned));
    }

    fn a_file_that_isnt_there_is_made_and_filled_out() {
        let mut disk = semihost_disk::SemihostDisk::open("new.bin", 8).unwrap();
        assert_eq!(disk.sector_count(), 8);
        let mut back = [0xff; SECTOR_SIZE];
        disk.read(7, &mut back).unwrap();
        assert_eq!(back, [0; SECTOR_SIZE]);
        disk.write(3, &[0x3c; SECTOR_SIZE]).unwrap();
        drop(disk);
        let fd = hermes::semihost::open(c"new.bin", hermes::semihost::OpenMode::RB).unwrap();
        assert_eq!(hermes::semihost::flen(fd), Ok(8 * SECTOR_SIZE));
        let mut byte = [0];
        hermes::semihost::seek(fd, 3 * SECTOR_SIZE + 100).unwrap();
        hermes::semihost::read(fd, &mut byte).unwrap();
        assert_eq!(byte, [0x3c]);
        hermes::semihost::close(fd).unwrap();
    }

    fn a_file_cut_short_under_it_is_an_error_not_old_data() {
        let mut disk = semihost_disk::SemihostDisk::open("short.bin", 4).unwrap();
        // Opened for writing again on the host, so emptied.
        let fd = hermes::semihost::open(c"short.bin", hermes::semihost::OpenMode::WB).unwrap();
        hermes::semihost::close(fd).unwrap();
        let mut back = [0x77; SECTOR_SIZE];
        assert_eq!(disk.read(2, &mut back), Err(StorageError::Device));
    }

    fn files_written_hold_up_for_the_host_to_check() {
        fs::mount("host", semihost_disk::open().unwrap()).unwrap();
        assert_eq!(fs::read("/host/FROMHOST.TXT").unwrap(), b"from the host\n");
        fs::write("/host/WRITTEN.TXT", b"written by hermes by semihosting\n").unwrap();
        fs::create_dir("/host/DIR").unwrap();
        for index in 0..10 {
            fs::write(&format!("/host/DIR/F{index}.BIN"), &vec![index as u8; 700 + index * 300]).unwrap();
        }
        for index in (0..10).step_by(2) {
            fs::remove_file(&format!("/host/DIR/F{index}.BIN")).unwrap();
        }
        drop(fs::unmount("host").unwrap());
        fs::mount("host", semihost_disk::open().unwrap()).unwrap();
        for index in (1..10).step_by(2) {
            assert_eq!(fs::read(&format!("/host/DIR/F{index}.BIN")).unwrap(), vec![index as u8; 700 + index * 300]);
        }
        assert_eq!(fs::read_dir("/host/DIR").unwrap().len(), 5);
        drop(fs::unmount("host").unwrap());
    }
}

hermes::ktest_main!("semihost_disk");
