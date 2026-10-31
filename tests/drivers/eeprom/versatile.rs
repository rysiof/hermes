//! An AT24 on real bit-banged I2C, under QEMU's model of the chip, in both sizes of address. QEMU's model
//! has no pages and no write cycle, so this can't catch a mistake in either: only the model in kcore,
//! which is by the same hand, can. What it shows is that the addressing and the bytes are right.
#![no_std]
#![no_main]

const PAGE: usize = 64;
const WORK: usize = 0x1000;

fn chip() -> &'static (dyn Eeprom + Sync) {
    hermes::eeprom::get("eeprom_big").expect("it should have started")
}

include!("common.rs");

fn small() -> &'static (dyn Eeprom + Sync) {
    hermes::eeprom::get("eeprom_small").expect("it should have started")
}

hermes::ktest! {
    fn each_knows_its_size() {
        assert_eq!(small().size(), 256);
        assert_eq!(chip().size(), 32768);
    }

    fn requests_past_the_end_are_refused() {
        check_out_of_range();
    }

    fn with_two_address_bytes_writes_cross_pages() {
        check_across_pages();
    }

    fn with_two_address_bytes_the_top_works() {
        check_top_of_chip();
    }

    fn with_two_address_bytes_the_high_byte_counts() {
        // These would be the same place if the high byte weren't getting through.
        chip().write(0x0123, &[0x11]).unwrap();
        chip().write(0x1123, &[0x22]).unwrap();
        let mut back = [0];
        chip().read(0x0123, &mut back).unwrap();
        assert_eq!(back, [0x11]);
    }

    fn with_one_address_byte_it_works_all_the_way_up() {
        let data: [u8; 256] = core::array::from_fn(|at| pattern(0x31, at));
        small().write(0, &data).unwrap();
        let mut back = [0; 256];
        small().read(0, &mut back).unwrap();
        assert_eq!(back, data);
        small().read(250, &mut back[..6]).unwrap();
        assert_eq!(back[..6], data[250..]);
    }

    fn the_two_chips_are_separate() {
        small().write(0x40, &[0xaa]).unwrap();
        chip().write(0x40, &[0xbb]).unwrap();
        let mut back = [0];
        small().read(0x40, &mut back).unwrap();
        assert_eq!(back, [0xaa]);
    }
}

hermes::ktest_main!("eeprom_versatile");
