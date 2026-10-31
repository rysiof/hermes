//! A disk QEMU was told is read-only, and tells the driver so.
#![no_std]
#![no_main]

use hermes::storage::{self, BlockDevice, SECTOR_SIZE, StorageError};

hermes::ktest! {
    fn it_can_be_read_but_not_written() {
        let mut disk = storage::virtio_disk("virtio_blk0").unwrap();
        let mut sector = [0; SECTOR_SIZE];
        disk.read(0, &mut sector).unwrap();
        // What mkfs.fat puts at the end of a boot sector, which shows it's really the disk.
        assert_eq!(sector[510..], [0x55, 0xaa]);
        assert_eq!(disk.write(0, &sector), Err(StorageError::Unsupported));
    }
}

hermes::ktest_main!("virtio_blk_read_only");
