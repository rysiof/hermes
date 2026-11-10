//! A Hermes disk in another machine, `tests/usbd:msc_device`, plugged into this machine's `qemu-xhci` by
//! QEMU's `usb-redir`: the host stack of §7.44 finds it and mounts the FAT the device made, reads the device's
//! file, and writes its own, which the device then reads through its own filesystem.
#![no_std]
#![no_main]

extern crate alloc;

use alloc::vec::Vec;
use hermes::fs;
use hermes::storage::{BlockDevice, SECTOR_SIZE};
use hermes::usb::{self, Class, ClassKind, Speed, UsbDisk};

/// The device's DISK_RAM_VOLUME_SIZE, in sectors.
const SECTORS: u64 = 256 * 1024 / 512;

fn open() -> UsbDisk {
    usb::wait_for(ClassKind::MassStorage, 0, 30_000).unwrap();
    usb::disk(0).unwrap()
}

hermes::ktest! {
    fn it_is_found_as_a_disk_at_high_speed() {
        let disk = open();
        assert_eq!(disk.sector_count(), SECTORS);
        let mut found = 0;
        usb::for_each_device(|device| {
            found += 1;
            assert!(matches!(device.class, Class::MassStorage { .. }), "{:?}", device.class);
            assert_eq!((device.info.device.vendor, device.info.device.product), (0x2fe3, 0x0003));
            assert_eq!(device.info.product.as_str(), "Hermes RAM disk");
            assert_eq!(device.speed, Speed::High);
            assert!(device.driven);
        })
        .unwrap();
        assert_eq!(found, 1);
    }

    fn sectors_written_are_read_back_across_several_transfers() {
        let mut disk = open();
        // Past the filesystem's own sectors, which the device's FAT doesn't use yet: 40 KiB, more than
        // the host's 8 KiB transfers, in one command each way.
        let at = SECTORS - 100;
        let data: Vec<u8> = (0..80 * SECTOR_SIZE).map(|i| (i as u32).wrapping_mul(2_654_435_761).to_le_bytes()[3]).collect();
        disk.write(at, &data).unwrap();
        let mut back = alloc::vec![0u8; data.len()];
        disk.read(at, &mut back).unwrap();
        assert!(back == data, "what came back differs");
    }

    fn the_devices_file_is_read_and_the_hosts_written() {
        fs::mount("usb", open()).unwrap();
        assert_eq!(fs::read("/usb/DEVICE.TXT").unwrap(), b"written by the device\n");
        fs::write("/usb/HOST.TXT", b"written by the host over usbredir\n").unwrap();
        drop(fs::unmount("usb").unwrap());
        // The device's console says what it found: tools/qemu_runner/usbredir_peer.py holds it to that.
        hermes::thread::sleep(1_000);
    }
}

hermes::ktest_main!("usbd_redir_msc");
