//! QEMU's `usb-storage` on its `qemu-xhci`, holding a FAT filesystem the host's mkfs.fat made, with a file
//! mtools put there. What's written here is checked by mtools and fsck.fat after the run.
#![no_std]
#![no_main]

extern crate alloc;

use alloc::format;
use alloc::vec;
use alloc::vec::Vec;
use hermes::fs;
use hermes::storage::{BlockDevice, SECTOR_SIZE, StorageError};
use hermes::usb::{self, Class, ClassKind, Setup, Speed, UsbDisk};

const SECTORS: u64 = 64 * 2048;
const MANY: usize = 70;

fn open() -> UsbDisk {
    usb::wait_for(ClassKind::MassStorage, 0, 10_000).unwrap();
    usb::disk(0).unwrap()
}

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
    fn the_stick_is_found_and_described() {
        open();
        let mut found = 0;
        usb::for_each_device(|device| {
            found += 1;
            assert!(matches!(device.class, Class::MassStorage { .. }));
            assert!(device.driven);
            // qemu-xhci puts its USB 3 ports first, and usb-storage can be a USB 3 device.
            assert_eq!(device.speed, Speed::Super);
            assert_eq!(device.info.device.vendor, 0x46f4);
            assert_eq!(device.info.manufacturer.as_str(), "QEMU");
            assert_eq!(device.info.product.as_str(), "QEMU USB HARDDRIVE");
        })
        .unwrap();
        assert_eq!(found, 1);
        assert_eq!(usb::controller(), Ok("qemu-xhci"));
    }

    fn the_controllers_interrupt_is_what_wakes_a_wait() {
        let before = usb::interrupts().unwrap();
        assert!(before.0, "its interrupt should be connected");
        let mut sector = [0; SECTOR_SIZE];
        open().read(0, &mut sector).unwrap();
        assert!(usb::interrupts().unwrap().1 > before.1);
    }

    fn the_disk_has_its_real_size() {
        assert_eq!(open().sector_count(), SECTORS);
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
        disk.write(start, &original).unwrap();
    }

    fn a_request_the_device_refuses_stalls_and_ep0_goes_on() {
        open();
        let mut buffer = [0u8; 64];
        // No descriptor has type 0x42, and QEMU's devices stall what they don't know.
        assert_eq!(
            usb::control_in(0, Setup::get_descriptor(0x42, 0, 0, 64), &mut buffer),
            Err(usb::UsbError::Stall)
        );
        for _ in 0..3 {
            assert_eq!(usb::control_in(0, Setup::get_descriptor(1, 0, 0, 18), &mut buffer), Ok(18));
            assert_eq!(buffer[..2], [18, 1]);
        }
        // Short: a configuration descriptor is less than was asked for, at super speed with each endpoint's
        // companion descriptor.
        assert_eq!(usb::control_in(0, Setup::get_descriptor(2, 0, 0, 64), &mut buffer), Ok(44));
    }

    fn the_command_ring_goes_round_more_than_once() {
        open();
        usb::no_ops(600).unwrap();
        let mut sector = [0; SECTOR_SIZE];
        open().read(0, &mut sector).unwrap();
    }

    fn a_file_from_the_host_can_be_read() {
        fs::mount("usb", open()).unwrap();
        assert_eq!(fs::read("/usb/FROMHOST.TXT").unwrap(), b"from the host\n");
        drop(fs::unmount("usb").unwrap());
    }

    fn files_written_hold_up_for_the_host_to_check() {
        fs::mount("usb", open()).unwrap();
        fs::write("/usb/WRITTEN.TXT", b"written by hermes over usb\n").unwrap();
        let _ = fs::create_dir("/usb/DIR");
        for index in 0..20 {
            fs::write(&format!("/usb/DIR/F{index}.BIN"), &vec![index as u8; 2000 + index * 100]).unwrap();
        }
        for index in (0..20).step_by(2) {
            fs::remove_file(&format!("/usb/DIR/F{index}.BIN")).unwrap();
        }
        for index in (1..20).step_by(2) {
            assert_eq!(fs::read(&format!("/usb/DIR/F{index}.BIN")).unwrap(), vec![index as u8; 2000 + index * 100]);
        }
        let big = pattern(5, 200_000);
        fs::write("/usb/BIG.BIN", &big).unwrap();
        assert_eq!(fs::read("/usb/BIG.BIN").unwrap(), big);
        drop(fs::unmount("usb").unwrap());
    }
}

hermes::ktest_main!("usb_storage");
