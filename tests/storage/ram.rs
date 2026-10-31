//! Flash, disks and files, in RAM, on every board.
#![no_std]
#![no_main]

extern crate alloc;

use alloc::format;
use alloc::vec;
use alloc::vec::Vec;
use hermes::fs::{self, File, FsError, OpenOptions, SeekFrom};
use hermes::mem;
use hermes::storage::{self, BlockDevice, Flash, SECTOR_SIZE, StorageError};
use hermes::sync::Semaphore;
use hermes::time::Timeout;

const DISK: usize = 1024 * 1024;

fn mounted(name: &str) {
    let mut disk = storage::ram_disk(DISK);
    fs::format(&mut disk).unwrap();
    fs::mount(name, disk).unwrap();
}

fn no_leak(body: impl FnOnce()) {
    let before = mem::stats();
    body();
    let after = mem::stats();
    assert_eq!(after.allocations, before.allocations);
    assert_eq!(after.free_bytes, before.free_bytes);
    mem::check().unwrap();
}

static WRITERS_DONE: Semaphore = Semaphore::new(0, 2);

fn writer(name: &str, fill: u8) {
    for round in 0..20 {
        let data = vec![fill; 500 + round * 40];
        fs::write(name, &data).unwrap();
        let back = fs::read(name).unwrap();
        assert_eq!(back, data, "another thread's data ended up in this file");
    }
    WRITERS_DONE.give();
}

fn writer_a() {
    writer("/shared/A.BIN", 0xaa);
}

fn writer_b() {
    writer("/shared/B.BIN", 0xbb);
}

hermes::thread!(WRITER_A, stack = 8192, priority = 10, writer_a);
hermes::thread!(WRITER_B, stack = 8192, priority = 10, writer_b);

hermes::ktest! {
    fn simulated_flash_enforces_flash_rules() {
        let mut flash = storage::sim_flash(64 * 1024, 4096, 4);
        assert_eq!(flash.write(0, &[0; 3]), Err(StorageError::Misaligned));
        flash.write(0, &[0x0f; 4]).unwrap();
        assert_eq!(flash.write(0, &[0xff; 4]), Err(StorageError::NotErased));
        flash.erase(0, 4096).unwrap();
        flash.write(0, &[0xff; 4]).unwrap();
    }

    fn flash_can_be_used_as_a_disk() {
        let flash = storage::sim_flash(64 * 1024, 4096, 4);
        let mut disk = storage::flash_as_disk(flash).unwrap();
        disk.write(0, &[1; SECTOR_SIZE]).unwrap();
        disk.write(0, &[2; SECTOR_SIZE]).unwrap();
        disk.flush().unwrap();
        let mut back = [0; SECTOR_SIZE];
        disk.read(0, &mut back).unwrap();
        assert_eq!(back, [2; SECTOR_SIZE]);
    }

    fn files_round_trip_through_a_ram_disk() {
        no_leak(|| {
            mounted("ram");
            fs::write("/ram/HELLO.TXT", b"hello").unwrap();
            assert_eq!(fs::read("/ram/hello.txt").unwrap(), b"hello");
            fs::create_dir("/ram/SUB").unwrap();
            fs::rename("/ram/HELLO.TXT", "/ram/SUB/MOVED.TXT").unwrap();
            let listing = fs::read_dir("/ram/SUB").unwrap();
            assert_eq!(listing.len(), 1);
            assert_eq!(listing[0].name(), "MOVED.TXT");
            fs::remove_file("/ram/SUB/MOVED.TXT").unwrap();
            fs::remove_dir("/ram/SUB").unwrap();
            drop(fs::unmount("ram").unwrap());
        });
    }

    fn data_survives_unmounting() {
        no_leak(|| {
            mounted("keep");
            fs::write("/keep/DATA.BIN", &[7; 5000]).unwrap();
            let disk = fs::unmount("keep").unwrap();
            assert_eq!(fs::read("/keep/DATA.BIN"), Err(FsError::NotMounted));
            fs::mount("keep", disk).unwrap();
            assert_eq!(fs::read("/keep/DATA.BIN").unwrap(), [7; 5000]);
            drop(fs::unmount("keep").unwrap());
        });
    }

    fn a_filesystem_works_on_simulated_flash() {
        no_leak(|| {
            let flash = storage::sim_flash(1024 * 1024, 4096, 4);
            let mut disk = storage::flash_as_disk(flash).unwrap();
            fs::format(&mut disk).unwrap();
            fs::mount("flash", disk).unwrap();
            for index in 0..10 {
                fs::write(&format!("/flash/F{index}.BIN"), &vec![index as u8; 3000]).unwrap();
            }
            let disk = fs::unmount("flash").unwrap();
            fs::mount("flash", disk).unwrap();
            for index in 0..10 {
                assert_eq!(fs::read(&format!("/flash/F{index}.BIN")).unwrap(), vec![index as u8; 3000]);
            }
            drop(fs::unmount("flash").unwrap());
        });
    }

    fn open_files_are_protected() {
        no_leak(|| {
            mounted("busy");
            let file = File::open("/busy/OPEN.TXT", OpenOptions::CREATE).unwrap();
            assert_eq!(File::open("/busy/OPEN.TXT", OpenOptions::READ).err(), Some(FsError::Busy));
            assert_eq!(fs::remove_file("/busy/OPEN.TXT"), Err(FsError::Busy));
            assert_eq!(fs::rename("/busy/OPEN.TXT", "/busy/B.TXT"), Err(FsError::Busy));
            assert_eq!(fs::unmount("busy").err(), Some(FsError::Busy));
            drop(file);
            fs::remove_file("/busy/OPEN.TXT").unwrap();
            drop(fs::unmount("busy").unwrap());
        });
    }

    fn files_read_write_and_seek() {
        no_leak(|| {
            mounted("seek");
            let mut file = File::open("/seek/F.BIN", OpenOptions::CREATE).unwrap();
            let data: Vec<u8> = (0..3000u32).map(|i| i as u8).collect();
            assert_eq!(file.write(&data).unwrap(), 3000);
            file.seek(SeekFrom::Start(1000)).unwrap();
            let mut piece = [0; 100];
            assert_eq!(file.read(&mut piece).unwrap(), 100);
            assert_eq!(piece[..], data[1000..1100]);
            file.close().unwrap();
            drop(fs::unmount("seek").unwrap());
        });
    }

    fn bad_paths_and_mounts_are_refused() {
        no_leak(|| {
            mounted("paths");
            assert_eq!(fs::read("no/slash"), Err(FsError::InvalidName));
            assert_eq!(fs::read("/nowhere/F.TXT"), Err(FsError::NotMounted));
            assert_eq!(fs::read("/paths/WAYTOOLONGNAME.TXT"), Err(FsError::InvalidName));
            assert_eq!(fs::mount("a/b", storage::ram_disk(DISK)), Err(FsError::InvalidName));
            let blank = storage::ram_disk(DISK);
            assert_eq!(fs::mount("blank", blank), Err(FsError::Corrupt));
            let mut other = storage::ram_disk(DISK);
            fs::format(&mut other).unwrap();
            assert_eq!(fs::mount("paths", other), Err(FsError::AlreadyExists));
            assert_eq!(fs::rename("/paths/A.TXT", "/other/A.TXT"), Err(FsError::Unsupported));
            assert_eq!(fs::unmount("nowhere").err(), Some(FsError::NotMounted));
            drop(fs::unmount("paths").unwrap());
        });
    }

    fn threads_can_share_a_volume() {
        mounted("shared");
        WRITER_A.start();
        WRITER_B.start();
        WRITERS_DONE.take(Timeout::from_millis(20_000)).unwrap();
        WRITERS_DONE.take(Timeout::from_millis(20_000)).unwrap();
        WRITER_A.join();
        WRITER_B.join();
        drop(fs::unmount("shared").unwrap());
    }

    fn a_big_file_comes_back_unchanged() {
        mounted("big");
        let image: Vec<u8> = (0..20000u32).map(|i| (i % 253) as u8).collect();
        fs::write("/big/APP.BIN", &image).unwrap();
        assert_eq!(fs::read("/big/APP.BIN").unwrap(), image);
        drop(fs::unmount("big").unwrap());
    }
}

hermes::ktest_main!("storage");
