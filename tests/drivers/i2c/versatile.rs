//! Bit-banged I2C under QEMU's model of ARM's SBCon, which runs its own state machine on the two lines
//! to QEMU's I2C bus, with real models of real chips on the end. `bus=i2c` on QEMU's command line takes
//! the first bus with that name, which is the last the machine made: shield 1.
#![no_std]
#![no_main]

use hermes::i2c::{self, I2cBus, I2cError, I2cMsg};

const TMP105: u8 = 0x48;
const EEPROM: u8 = 0x50;
const NOBODY: u8 = 0x51;
const TMP_CONFIG: u8 = 1;
const TMP_LOW: u8 = 2;
const TMP_TEMPERATURE: u8 = 0;

fn bus() -> &'static (dyn I2cBus + Sync) {
    i2c::get("i2c_shield1").expect("it should have started")
}

hermes::ktest! {
    fn all_four_buses_start() {
        for name in ["i2c_touch", "i2c_audio", "i2c_shield0", "i2c_shield1"] {
            assert!(i2c::get(name).is_some(), "{}", name);
        }
    }

    fn each_chip_only_answers_on_its_own_bus() {
        for name in ["i2c_touch", "i2c_audio", "i2c_shield0"] {
            let empty = i2c::get(name).unwrap();
            assert_eq!(empty.probe(EEPROM), Ok(false), "{}", name);
            assert_eq!(empty.probe(TMP105), Ok(false), "{}", name);
        }
        assert_eq!(bus().probe(EEPROM), Ok(true));
        assert_eq!(bus().probe(TMP105), Ok(true));
    }

    fn nobody_at_an_address_is_an_address_nack() {
        assert_eq!(bus().write(NOBODY, &[0]), Err(I2cError::AddressNack));
        assert_eq!(bus().read(NOBODY, &mut [0]), Err(I2cError::AddressNack));
        assert_eq!(bus().write_read(NOBODY, &[0], &mut [0]), Err(I2cError::AddressNack));
        // And the bus is none the worse for it.
        assert_eq!(bus().probe(EEPROM), Ok(true));
    }

    fn the_eeprom_keeps_what_it_is_given() {
        bus().write(EEPROM, &[0x20, 0xde, 0xad, 0xbe, 0xef]).unwrap();
        let mut back = [0; 4];
        bus().write_read(EEPROM, &[0x20], &mut back).unwrap();
        assert_eq!(back, [0xde, 0xad, 0xbe, 0xef]);
    }

    fn addresses_and_data_can_be_separate_buffers() {
        bus().transfer(EEPROM, &mut [I2cMsg::Write(&[0x40]), I2cMsg::Write(&[1, 2]), I2cMsg::Write(&[3])]).unwrap();
        let (mut first, mut rest) = ([0; 1], [0; 2]);
        bus().transfer(EEPROM, &mut [I2cMsg::Write(&[0x40]), I2cMsg::Read(&mut first), I2cMsg::Read(&mut rest)]).unwrap();
        assert_eq!((first, rest), ([1], [2, 3]));
    }

    fn a_read_carries_on_from_where_the_last_one_stopped() {
        bus().write(EEPROM, &[0x60, 7, 8, 9]).unwrap();
        bus().write(EEPROM, &[0x60]).unwrap();
        let mut one = [0];
        bus().read(EEPROM, &mut one).unwrap();
        assert_eq!(one, [7]);
        bus().read(EEPROM, &mut one).unwrap();
        assert_eq!(one, [8]);
    }

    fn a_long_read_goes_right_over_the_top_of_a_page() {
        let data: [u8; 64] = core::array::from_fn(|i| 0x80 + i as u8);
        let mut message = [0; 65];
        message[0] = 0x80;
        message[1..].copy_from_slice(&data);
        bus().write(EEPROM, &message).unwrap();
        let mut back = [0; 64];
        bus().write_read(EEPROM, &[0x80], &mut back).unwrap();
        assert_eq!(back, data);
    }

    fn a_different_kind_of_chip_has_registers_to_write_and_read() {
        // Written from TI's datasheet for a TMP105: the first byte picks a register.
        bus().write(TMP105, &[TMP_LOW, 0x12, 0x30]).unwrap();
        let mut back = [0; 2];
        bus().write_read(TMP105, &[TMP_LOW], &mut back).unwrap();
        assert_eq!(back, [0x12, 0x30]);
        bus().write(TMP105, &[TMP_CONFIG, 0x60]).unwrap();
        let mut config = [0];
        bus().write_read(TMP105, &[TMP_CONFIG], &mut config).unwrap();
        assert_eq!(config[0] & 0x60, 0x60);
    }

    fn a_register_pointer_stays_where_it_was_put() {
        bus().write(TMP105, &[TMP_TEMPERATURE]).unwrap();
        let mut first = [0; 2];
        bus().read(TMP105, &mut first).unwrap();
        let mut second = [0; 2];
        bus().read(TMP105, &mut second).unwrap();
        assert_eq!(first, second, "the temperature doesn't move by itself here");
    }
}

hermes::ktest_main!("i2c_versatile");
