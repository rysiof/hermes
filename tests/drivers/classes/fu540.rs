//! Two things on QEMU's FU540: its OTP fuses, with the serial number the machine was given, and the PHY
//! on its GEM's management bus.
#![no_std]
#![no_main]

use hermes::mdio::{self, MdioError, REGISTER_ADVERTISE, REGISTER_ID_1, REGISTER_ID_2};
use hermes::otp::{self, OtpError};

/// As this test's command line says.
const SERIAL: u32 = 0x1234_5678;
const SERIAL_AT: usize = 0xfc * 4;
const FREE_WORD: usize = 16 * 4;
/// Marvell's 88E1111, as QEMU's GEM has it.
const PHY_ID: u32 = 0x0141_0cc2;

fn word(offset: usize) -> u32 {
    let mut bytes = [0; 4];
    otp::get("otp0").unwrap().read(offset, &mut bytes).unwrap();
    u32::from_le_bytes(bytes)
}

hermes::ktest! {
    fn its_serial_number_is_in_its_fuses_with_the_inverse_after_it() {
        assert_eq!(word(SERIAL_AT), SERIAL);
        assert_eq!(word(SERIAL_AT + 4), !SERIAL);
    }

    fn a_word_that_has_never_been_programmed_is_all_ones() {
        assert_eq!(word(FREE_WORD - 4), u32::MAX);
    }

    fn a_word_programs_and_reads_back_and_then_it_is_stuck() {
        let device = otp::get("otp0").unwrap();
        device.program(FREE_WORD, &0xa5a5_1234u32.to_le_bytes()).unwrap();
        assert_eq!(word(FREE_WORD), 0xa5a5_1234);
        assert_eq!(device.program(FREE_WORD, &0x0000_0000u32.to_le_bytes()), Err(OtpError::NotProgrammable));
        assert_eq!(word(FREE_WORD), 0xa5a5_1234);
    }

    fn only_whole_words_inside_it_are_done() {
        let device = otp::get("otp0").unwrap();
        assert_eq!(device.read(2, &mut [0; 4]), Err(OtpError::NotAligned));
        assert_eq!(device.read(device.size(), &mut [0; 4]), Err(OtpError::OutOfRange));
    }

    fn the_phy_is_found_and_says_what_it_is() {
        let bus = mdio::get("mdio0").unwrap();
        let (address, id) = mdio::find_phy(bus).unwrap().expect("the machine has one");
        assert_eq!(id, PHY_ID);
        assert_eq!(u32::from(bus.read(address, REGISTER_ID_1).unwrap()), PHY_ID >> 16);
        assert_eq!(u32::from(bus.read(address, REGISTER_ID_2).unwrap()), PHY_ID & 0xffff);
    }

    fn nobody_else_on_the_bus_answers() {
        let bus = mdio::get("mdio0").unwrap();
        let (address, _) = mdio::find_phy(bus).unwrap().unwrap();
        assert_eq!(bus.read((address + 1) % 32, REGISTER_ID_1), Ok(mdio::ABSENT));
    }

    fn a_register_of_the_phy_keeps_what_it_is_told() {
        let bus = mdio::get("mdio0").unwrap();
        let (address, _) = mdio::find_phy(bus).unwrap().unwrap();
        bus.write(address, REGISTER_ADVERTISE, 0x01e1).unwrap();
        assert_eq!(bus.read(address, REGISTER_ADVERTISE), Ok(0x01e1));
        bus.write(address, REGISTER_ADVERTISE, 0x0061).unwrap();
        assert_eq!(bus.read(address, REGISTER_ADVERTISE), Ok(0x0061));
        assert_eq!(bus.read(32, 0), Err(MdioError::InvalidAddress));
    }
}

hermes::ktest_main!("classes_fu540");
