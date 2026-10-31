//! A blank disk formatted here, for the host's fsck.fat and mtools to judge.
#![no_std]
#![no_main]

use hermes::fs::{self, FatKind};
use hermes::storage;

hermes::ktest! {
    fn formatting_makes_a_good_filesystem() {
        // Nothing there yet to mount, though that's not an error of the disk's.
        assert!(fs::mount("vd", storage::virtio_disk("virtio_blk0").unwrap()).is_err());
        let mut disk = storage::virtio_disk("virtio_blk0").unwrap();
        assert_eq!(fs::format(&mut disk).unwrap(), FatKind::Fat16);
        fs::mount("vd", disk).unwrap();
        fs::write("/vd/WRITTEN.TXT", b"written by hermes\n").unwrap();
        fs::create_dir("/vd/DIR").unwrap();
        fs::write("/vd/DIR/ALSO.TXT", b"also").unwrap();
        drop(fs::unmount("vd").unwrap());
    }
}

hermes::ktest_main!("virtio_blk_format");
