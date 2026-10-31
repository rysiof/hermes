//! `kcore::storage::spi_nor` through the PL022 driver, under QEMU's models of both, which were written
//! by other people from real chips' datasheets.
//!
//! Nothing a guest can touch in this machine moves a chip select: QEMU's PL022 has no line for it, and
//! MPS2's FPGA has a register that only remembers what's put in it. Left alone, a chip is selected for
//! ever, so only its first command works. So the chip select here comes from the test bench, which pulls
//! the chip model's line through QEMU's qtest protocol, and waits for that to be done. The line isn't
//! real, then, but what's between it and the kernel is, and a board with a real one has a pin for it.
#![no_std]
#![no_main]

use hermes::spi::{self, ChipSelect, SpiError, SpiNor};
use hermes::test::bench;
use hermes_kcore::spi::SpiDevice;
use hermes_kcore::storage::{Flash, StorageError};

const SECTOR: usize = 4096;
const MIB: usize = 1024 * 1024;

struct BenchCs(&'static str);

impl ChipSelect for BenchCs {
    fn set_active(&self, active: bool) -> Result<(), SpiError> {
        // The chip's select is active low.
        bench(
            "qtest",
            format_args!(
                "set_irq_in /machine/peripheral/{} ssi-gpio-cs 0 {}",
                self.0,
                u8::from(!active)
            ),
        );
        Ok(())
    }
}

static SFDP: BenchCs = BenchCs("nor_sfdp");
static PLAIN: BenchCs = BenchCs("nor_plain");
static BIG: BenchCs = BenchCs("nor_big");

/// Lets go of all of them: at reset each thinks it's selected, and all would answer together.
fn release_all() {
    for cs in [&SFDP, &PLAIN, &BIG] {
        cs.set_active(false).unwrap();
    }
}

fn open(name: &str, cs: &'static BenchCs) -> Result<SpiNor<SpiDevice<'static>>, StorageError> {
    release_all();
    spi::nor(name, Some(cs))
}

/// What flash does, on the chip's own terms.
fn check_flash_rules(nor: &mut SpiNor<SpiDevice<'static>>, at: usize) {
    nor.erase(at, SECTOR).unwrap();
    let mut back = [0; 16];
    nor.read(at, &mut back).unwrap();
    assert_eq!(back, [0xff; 16], "erased means all ones");
    nor.write(at + 3, &[0xf0, 0x12, 0x34]).unwrap();
    nor.read(at + 2, &mut back[..5]).unwrap();
    assert_eq!(back[..5], [0xff, 0xf0, 0x12, 0x34, 0xff]);
    nor.write(at + 3, &[0x3c]).unwrap();
    nor.read(at + 3, &mut back[..1]).unwrap();
    assert_eq!(back[0], 0x30, "programming only ever clears bits");
    nor.erase(at, SECTOR).unwrap();
    nor.read(at + 3, &mut back[..1]).unwrap();
    assert_eq!(back[0], 0xff);
}

fn check_across_pages(nor: &mut SpiNor<SpiDevice<'static>>, at: usize) {
    nor.erase(at, 2 * SECTOR).unwrap();
    let data: [u8; 700] = core::array::from_fn(|i| (i as u8).wrapping_mul(29) ^ 0x5a);
    nor.write(at + 100, &data).unwrap();
    let mut back = [0; 700];
    nor.read(at + 100, &mut back).unwrap();
    assert_eq!(back, data);
    let mut before = [0];
    nor.read(at + 99, &mut before).unwrap();
    assert_eq!(before, [0xff]);
}

hermes::ktest! {
    fn a_chip_with_tables_says_how_big_it_is() {
        let nor = open("nor_sfdp", &SFDP).unwrap();
        assert_eq!(nor.jedec_id(), [0xef, 0x40, 0x14], "QEMU's Winbond W25Q80BL");
        assert_eq!(nor.geometry().size, MIB, "from QEMU's SFDP tables, not the devicetree's 8 KiB");
    }

    fn a_chip_without_tables_goes_by_the_devicetree() {
        let nor = open("nor_plain", &PLAIN).unwrap();
        assert_eq!(nor.jedec_id(), [0x20, 0xba, 0x18], "QEMU's Micron N25Q128");
        assert_eq!(nor.geometry().size, 16 * MIB);
    }

    fn erase_program_and_read_on_a_small_chip() {
        let mut nor = open("nor_sfdp", &SFDP).unwrap();
        check_flash_rules(&mut nor, 3 * SECTOR);
        check_across_pages(&mut nor, 5 * SECTOR);
    }

    fn erase_program_and_read_on_a_middling_chip() {
        let mut nor = open("nor_plain", &PLAIN).unwrap();
        check_flash_rules(&mut nor, 15 * MIB);
    }

    fn with_four_address_bytes_it_reaches_past_16_mib() {
        let mut nor = open("nor_big", &BIG).unwrap();
        assert_eq!(nor.jedec_id()[0], 0xef, "QEMU's Winbond W25Q256");
        assert_eq!(nor.geometry().size, 32 * MIB);
        let high = 20 * MIB;
        check_flash_rules(&mut nor, high);
        // Written high, and the same place 16 MiB down is untouched, so the top byte is getting there.
        nor.erase(high - 16 * MIB, SECTOR).unwrap();
        nor.write(high, &[0x77]).unwrap();
        let mut back = [0];
        nor.read(high - 16 * MIB, &mut back).unwrap();
        assert_eq!(back, [0xff]);
    }

    fn each_chip_only_hears_when_it_is_selected() {
        let mut one = open("nor_sfdp", &SFDP).unwrap();
        let mut two = open("nor_plain", &PLAIN).unwrap();
        one.erase(0, SECTOR).unwrap();
        two.erase(0, SECTOR).unwrap();
        one.write(0, &[0x11]).unwrap();
        two.write(0, &[0x22]).unwrap();
        let mut back = [0];
        one.read(0, &mut back).unwrap();
        assert_eq!(back, [0x11]);
        two.read(0, &mut back).unwrap();
        assert_eq!(back, [0x22]);
    }

    fn what_is_past_the_end_never_reaches_the_chip() {
        let mut nor = open("nor_sfdp", &SFDP).unwrap();
        assert_eq!(nor.read(MIB, &mut [0]), Err(StorageError::OutOfRange));
        assert_eq!(nor.write(MIB - 1, &[0, 0]), Err(StorageError::OutOfRange));
        assert_eq!(nor.erase(1, SECTOR), Err(StorageError::Misaligned));
    }
}

hermes::ktest_main!("spi_nor_pl022");
