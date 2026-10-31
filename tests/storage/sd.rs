//! A real SD card through a real host controller, holding a filesystem the host's tools made.
#![no_std]
#![no_main]

extern crate alloc;

use alloc::format;
use alloc::vec;
use hermes::fs;
use hermes::loader;
use hermes::storage::{self, BlockDevice, SECTOR_SIZE};
use hermes::thread::ThreadEnd;

fn mount() -> fs::FatKind {
    fs::mount("sd", storage::sd_card().unwrap()).unwrap()
}

hermes::ktest! {
    fn the_card_answers_with_its_real_size() {
        let card = storage::sd_card().unwrap();
        // The test's own disk is 64 MiB or 4 GiB, and either is a whole number of MiB.
        assert!(card.sector_count() >= 64 * 2048);
    }

    fn sectors_can_be_read_and_written_directly() {
        let mut card = storage::sd_card().unwrap();
        let last = card.sector_count() - 1;
        let mut original = [0; SECTOR_SIZE];
        card.read(last, &mut original).unwrap();
        let pattern = [0x5a; 2 * SECTOR_SIZE];
        card.write(last - 1, &pattern).unwrap();
        let mut back = [0; 2 * SECTOR_SIZE];
        card.read(last - 1, &mut back).unwrap();
        assert_eq!(back, pattern);
        card.write(last - 1, &[0; 2 * SECTOR_SIZE]).unwrap();
        assert!(card.read(last + 1, &mut original).is_err());
    }

    fn a_file_from_the_host_can_be_read() {
        mount();
        assert_eq!(fs::read("/sd/FROMHOST.TXT").unwrap(), b"from the host\n");
    }

    fn files_written_here_hold_up_for_the_host_to_check() {
        fs::write("/sd/WRITTEN.TXT", b"written by hermes\n").unwrap();
        fs::create_dir("/sd/DIR").unwrap();
        for index in 0..30 {
            fs::write(&format!("/sd/DIR/F{index}.BIN"), &vec![index as u8; 2000 + index * 100]).unwrap();
        }
        for index in (0..30).step_by(2) {
            fs::remove_file(&format!("/sd/DIR/F{index}.BIN")).unwrap();
        }
        for index in (1..30).step_by(2) {
            assert_eq!(fs::read(&format!("/sd/DIR/F{index}.BIN")).unwrap(), vec![index as u8; 2000 + index * 100]);
        }
        // A file bigger than a cluster on any of them, and bigger than the cache many times over.
        let big = vec![0xcd; 300_000];
        fs::write("/sd/BIG.BIN", &big).unwrap();
        assert_eq!(fs::read("/sd/BIG.BIN").unwrap(), big);
        drop(fs::unmount("sd").unwrap());
    }

    fn it_all_comes_back_after_a_fresh_look_at_the_card() {
        mount();
        assert_eq!(fs::read("/sd/WRITTEN.TXT").unwrap(), b"written by hermes\n");
        assert_eq!(fs::read_dir("/sd/DIR").unwrap().len(), 15);
        drop(fs::unmount("sd").unwrap());
    }

    fn an_app_can_be_loaded_from_a_file_on_the_card() {
        mount();
        fs::write("/sd/HELLO.ELF", loader::embedded("hello").unwrap()).unwrap();
        // Off the card and back, so that it's the card's copy that runs.
        drop(fs::unmount("sd").unwrap());
        mount();
        let image = fs::read("/sd/HELLO.ELF").unwrap();
        let module = loader::load(&image).unwrap();
        drop(image);
        assert_eq!(loader::wait(module), Some(ThreadEnd::Exited(7)));
        loader::unload(module).unwrap();
        fs::remove_file("/sd/HELLO.ELF").unwrap();
        drop(fs::unmount("sd").unwrap());
    }
}

hermes::ktest_main!("sd");
