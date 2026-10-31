//! The AT24 logic over an SMBus controller and QEMU's `smbus-eeprom`, on q35. That chip has no pages or
//! write cycle, so this can only catch mistakes in the bytes and addresses.
#![no_std]
#![no_main]

const PAGE: usize = 8;
const WORK: usize = 0x20;

fn chip() -> &'static (dyn Eeprom + Sync) {
    hermes::eeprom::get("eeprom0").expect("it should have started")
}

include!("common.rs");

hermes::ktest! {
    fn it_knows_its_size() {
        assert_eq!(chip().size(), 256);
    }

    fn requests_past_the_end_are_refused() {
        check_out_of_range();
    }

    fn writes_cross_pages() {
        check_across_pages();
    }

    fn the_top_of_the_chip_works() {
        check_top_of_chip();
    }

    fn all_of_it_at_once() {
        write_and_check(0, 256, 0x12);
    }

    fn it_starts_out_as_the_machine_made_it() {
        // Each `chip` of the machine's is zeros until written, and only this suite uses this one.
        let other = hermes::i2c::get("smbus0").unwrap();
        let mut back = [0xff; 16];
        other.write_read(0x57, &[0], &mut back).unwrap();
        assert_eq!(back, [0; 16]);
    }
}

hermes::ktest_main!("eeprom_smbus");
