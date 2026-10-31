//! Intel's ICH9 SMBus controller under QEMU's model of it, on q35, whose machine gives it eight 256-byte
//! EEPROMs from 0x50, each starting all zeros. An SMBus controller can't do all that an I2C bus
//! can, and what it can't, it's asked to here, to see it refuse.
#![no_std]
#![no_main]

use hermes::i2c::{self, I2cBus, I2cError, I2cMsg};

const FIRST: u8 = 0x50;
const LAST: u8 = 0x57;
const NOBODY: u8 = 0x58;

fn bus() -> &'static (dyn I2cBus + Sync) {
    i2c::get("smbus0").expect("it should have found it on PCI")
}

hermes::ktest! {
    fn it_is_where_the_devicetree_says() {
        assert!(hermes::device::get("smbus0").unwrap().is_ready());
    }

    fn eight_chips_answer_and_nothing_else_does() {
        for address in FIRST..=LAST {
            assert_eq!(bus().probe(address), Ok(true), "{:#x}", address);
        }
        assert_eq!(bus().probe(FIRST - 1), Ok(false));
        assert_eq!(bus().probe(NOBODY), Ok(false));
    }

    fn nobody_is_reported_by_every_protocol() {
        assert_eq!(bus().write(NOBODY, &[1]), Err(I2cError::AddressNack));
        assert_eq!(bus().write(NOBODY, &[1, 2]), Err(I2cError::AddressNack));
        assert_eq!(bus().write(NOBODY, &[1, 2, 3, 4]), Err(I2cError::AddressNack));
        assert_eq!(bus().read(NOBODY, &mut [0]), Err(I2cError::AddressNack));
        assert_eq!(bus().write_read(NOBODY, &[0], &mut [0]), Err(I2cError::AddressNack));
        assert_eq!(bus().write_read(NOBODY, &[0], &mut [0, 0]), Err(I2cError::AddressNack));
        // None of which leaves it unable to carry on.
        assert_eq!(bus().probe(FIRST), Ok(true));
    }

    fn one_byte_at_a_time() {
        bus().write(FIRST, &[0x10, 0xa5]).unwrap();
        let mut back = [0];
        bus().write_read(FIRST, &[0x10], &mut back).unwrap();
        assert_eq!(back, [0xa5]);
    }

    fn a_block_of_a_few_bytes_and_of_as_many_as_it_takes() {
        bus().write(FIRST, &[0x20, 1, 2, 3]).unwrap();
        let mut message = [0; 33];
        message[0] = 0x40;
        for (at, slot) in message[1..].iter_mut().enumerate() {
            *slot = 0x80 + at as u8;
        }
        bus().write(FIRST, &message).unwrap();
        let mut back = [0; 3];
        bus().write_read(FIRST, &[0x20], &mut back).unwrap();
        assert_eq!(back, [1, 2, 3]);
        let mut block = [0; 32];
        bus().write_read(FIRST, &[0x40], &mut block).unwrap();
        assert_eq!(block[..], message[1..]);
    }

    fn the_two_byte_read_is_the_shortest_block_read() {
        bus().write(FIRST, &[0x70, 0x11, 0x22]).unwrap();
        let mut back = [0; 2];
        bus().write_read(FIRST, &[0x70], &mut back).unwrap();
        assert_eq!(back, [0x11, 0x22]);
    }

    fn reads_carry_on_from_where_the_chip_got_to() {
        bus().write(FIRST, &[0x90, 5, 6, 7]).unwrap();
        bus().write(FIRST, &[0x90]).unwrap();
        let mut back = [0; 3];
        bus().read(FIRST, &mut back).unwrap();
        assert_eq!(back, [5, 6, 7]);
    }

    fn each_chip_keeps_its_own() {
        bus().write(FIRST + 1, &[0xa0, 0x51]).unwrap();
        bus().write(FIRST + 2, &[0xa0, 0x52]).unwrap();
        let mut back = [0];
        bus().write_read(FIRST + 1, &[0xa0], &mut back).unwrap();
        assert_eq!(back, [0x51]);
        bus().write_read(FIRST + 2, &[0xa0], &mut back).unwrap();
        assert_eq!(back, [0x52]);
    }

    fn it_only_answers_where_the_driver_has_let_it() {
        // Firmware has already turned on I/O decoding, which would hide the driver not doing so, so this
        // turns it off first, and has the driver's way of mapping it bring it back.
        use hermes_drivers::storage::pci;
        use hermes_dt::labels::smbus0 as node;
        const COMMAND: usize = 4;
        const COMMAND_IO: u32 = 1;
        let found = pci::at(node::SLOT as usize, node::FUNCTION as usize, node::VENDOR_ID as u16, node::DEVICE_ID as u16);
        let function = found.expect("it's where the devicetree says");
        function.config_write32(COMMAND, function.config_read32(COMMAND) & !COMMAND_IO);
        assert_ne!(bus().probe(FIRST), Ok(true), "nothing should be answering now");
        function.map_io_bar(4, node::IO_BASE as u16);
        assert_eq!(bus().probe(FIRST), Ok(true));
    }

    fn what_smbus_cannot_do_is_refused() {
        assert_eq!(bus().write_read(FIRST, &[0, 0], &mut [0]), Err(I2cError::Unsupported));
        assert_eq!(bus().write(FIRST, &[0; 34]), Err(I2cError::Unsupported));
        let (mut one, mut two) = ([0], [0]);
        assert_eq!(
            bus().transfer(FIRST, &mut [I2cMsg::Read(&mut one), I2cMsg::Read(&mut two)]),
            Err(I2cError::Unsupported)
        );
    }
}

hermes::ktest_main!("i2c_ich9");
