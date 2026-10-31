//! `kcore::storage::spi_nor` under a kernel, on every board, through a simulated controller and chip.
//! Those are software by the same hand as the protocol, so this shows the two agree, and what's above
//! a controller works. `nor_pl022.rs` is what has a real controller and a real chip's model.
#![no_std]
#![no_main]

use hermes::spi::{self, SpiConfig, SpiController, SpiDevice};
use hermes_drivers::spi::sim::sim_spi0::CONTROLLER as SIM;
use hermes_kcore::storage::Flash;
use hermes_kcore::storage::StorageError;
use hermes_kcore::storage::spi_nor::SpiBus;

const SECTOR: usize = 4096;
const MIB: usize = 1024 * 1024;

fn controller() -> &'static (dyn SpiController + Sync) {
    spi::get("sim_spi0").expect("it should have started")
}

fn device() -> SpiDevice<'static> {
    SpiDevice {
        controller: controller(),
        config: SpiConfig::new(1_000_000),
        cs: None,
    }
}

hermes::ktest! {
    fn it_starts_and_is_found_as_a_controller() {
        assert!(hermes::device::get("sim_spi0").unwrap().is_ready());
        assert!(hermes::device::get("nor0").unwrap().is_ready());
    }

    fn the_chip_says_who_it_is_and_how_big() {
        let nor = spi::nor("nor0", None).unwrap();
        assert_eq!(nor.jedec_id(), [0xef, 0x40, 0x14]);
        assert_eq!(nor.geometry().size, MIB, "from its SFDP tables, rather than the devicetree's half of that");
        assert_eq!(nor.geometry().erase_size, SECTOR);
    }

    fn erase_program_and_read_keep_to_flash_rules() {
        let mut nor = spi::nor("nor0", None).unwrap();
        let at = 8 * SECTOR;
        nor.erase(at, SECTOR).unwrap();
        let mut back = [0; 8];
        nor.read(at, &mut back).unwrap();
        assert_eq!(back, [0xff; 8]);
        nor.write(at, &[0xf0, 0xf0, 0xf0, 0xf0]).unwrap();
        nor.write(at, &[0x3c, 0x3c, 0x3c, 0x3c]).unwrap();
        nor.read(at, &mut back[..4]).unwrap();
        assert_eq!(back[..4], [0x30; 4], "programming only ever clears bits");
        nor.erase(at, SECTOR).unwrap();
        nor.read(at, &mut back).unwrap();
        assert_eq!(back, [0xff; 8]);
    }

    fn a_write_over_several_pages_is_split_up_and_reads_back() {
        let mut nor = spi::nor("nor0", None).unwrap();
        let at = 16 * SECTOR + 200;
        nor.erase(16 * SECTOR, SECTOR).unwrap();
        let data: [u8; 600] = core::array::from_fn(|i| (i * 7) as u8);
        nor.write(at, &data).unwrap();
        let mut back = [0; 600];
        nor.read(at, &mut back).unwrap();
        assert_eq!(back, data);
        assert_eq!(SIM.with_chip(|chip| chip.wraps()), Ok(0), "a program must never run over a page");
        assert_eq!(SIM.with_chip(|chip| chip.rejected()), Ok(0), "it never asked for what it wasn't allowed");
    }

    fn what_is_past_the_end_never_reaches_the_chip() {
        let mut nor = spi::nor("nor0", None).unwrap();
        assert_eq!(nor.read(MIB, &mut [0]), Err(StorageError::OutOfRange));
        assert_eq!(nor.write(MIB - 1, &[0, 0]), Err(StorageError::OutOfRange));
        assert_eq!(nor.erase(MIB, SECTOR), Err(StorageError::OutOfRange));
        assert_eq!(nor.erase(1, SECTOR), Err(StorageError::Misaligned));
    }

    fn the_plain_transaction_of_the_class_works() {
        let mut device = device();
        let mut id = [0; 3];
        device.transfer(&[0x9f], &[], &mut id).unwrap();
        assert_eq!(id, [0xef, 0x40, 0x14]);
    }

    fn a_loopback_comes_straight_back() {
        let mut back = [0; 4];
        let config = SpiConfig::new(1_000_000).loopback();
        controller().transceive(&config, None, &[1, 2, 3, 4], &mut back).unwrap();
        assert_eq!(back, [1, 2, 3, 4]);
    }

    fn zero_hertz_is_refused() {
        assert!(controller().transceive(&SpiConfig::new(0), None, &[1], &mut [0]).is_err());
    }
}

#[cfg(CONFIG_MULTITHREADING)]
mod threads {
    use super::*;
    use core::sync::atomic::{AtomicU32, Ordering::SeqCst};
    use hermes::thread;

    /// Longer than a thread waiting for the bus sleeps for, so that it tries again while this has it.
    fn let_others_run() {
        thread::sleep(5);
    }

    static DONE: AtomicU32 = AtomicU32::new(0);

    fn identify() {
        let mut device = device();
        for _ in 0..10 {
            let mut id = [0; 3];
            device.transfer(&[0x9f], &[], &mut id).unwrap();
            assert_eq!(
                id,
                [0xef, 0x40, 0x14],
                "another thread got onto the bus part way through"
            );
            let mut status = [0xff];
            device.transfer(&[0x05], &[], &mut status).unwrap();
            assert_eq!(status[0] & 2, 0, "nobody's asked for a write");
        }
        DONE.fetch_add(1, SeqCst);
    }

    hermes::thread!(FIRST, stack = 4096, priority = 5, identify);
    hermes::thread!(SECOND, stack = 4096, priority = 5, identify);

    hermes::ktest! {
        fn threads_take_turns_on_the_bus() {
            DONE.store(0, SeqCst);
            SIM.set_transfer_hook(Some(let_others_run));
            FIRST.start();
            SECOND.start();
            FIRST.join();
            SECOND.join();
            SIM.set_transfer_hook(None);
            assert_eq!(DONE.load(SeqCst), 2);
        }
    }
}

#[cfg(CONFIG_FILE_SYSTEM)]
mod files {
    use super::*;
    use hermes::{fs, storage};

    hermes::ktest! {
        fn a_filesystem_lives_on_the_chip() {
            let nor = spi::nor("nor0", None).unwrap();
            let mut disk = storage::flash_as_disk(nor).unwrap();
            fs::format(&mut disk).unwrap();
            fs::mount("nor", disk).unwrap();
            fs::write("/nor/ON_NOR.TXT", b"on a simulated chip").unwrap();
            assert_eq!(&fs::read("/nor/ON_NOR.TXT").unwrap()[..], b"on a simulated chip");
            fs::unmount("nor").unwrap();
            // Nothing's held in RAM now, so this has to come off the chip.
            let nor = spi::nor("nor0", None).unwrap();
            fs::mount("nor", storage::flash_as_disk(nor).unwrap()).unwrap();
            assert_eq!(&fs::read("/nor/ON_NOR.TXT").unwrap()[..], b"on a simulated chip");
            fs::unmount("nor").unwrap();
        }
    }
}

hermes::ktest_main!("spi_sim");
