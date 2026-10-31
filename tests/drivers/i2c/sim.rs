//! A simulated bus, on every board: what's above an I2C bus, through the device model, with the real
//! bit-banging code moving simulated wires. It's all software, including the chip on the end, so this
//! says nothing about hardware. `versatile.rs` and `ich9.rs` are for that.
#![no_std]
#![no_main]

use hermes::i2c::{self, I2cBus, I2cError, I2cMsg};
use hermes_drivers::i2c::sim::sim_i2c0::BUS as SIM;

const CHIP: u8 = 0x50;
const NOBODY: u8 = 0x51;

fn bus() -> &'static (dyn I2cBus + Sync) {
    i2c::get("sim_i2c0").expect("it should have started")
}

/// A chip that's writing doesn't answer, so a test that writes has to wait.
fn wait_until_written() {
    while !bus().probe(CHIP).unwrap() {}
}

hermes::ktest! {
    fn found_by_label_and_by_path() {
        let device = hermes::device::get("sim_i2c0").unwrap();
        assert!(device.is_ready());
        assert_eq!(hermes::device::get(device.path()).unwrap().path(), device.path());
    }

    fn nobody_at_an_address_is_reported() {
        assert_eq!(bus().write(NOBODY, &[0]), Err(I2cError::AddressNack));
        assert_eq!(bus().read(NOBODY, &mut [0]), Err(I2cError::AddressNack));
        assert_eq!(bus().probe(NOBODY), Ok(false));
    }

    fn nonsense_is_refused() {
        assert_eq!(bus().write(0x80, &[0]), Err(I2cError::InvalidMessage));
        assert_eq!(bus().read(CHIP, &mut []), Err(I2cError::InvalidMessage));
        assert_eq!(bus().transfer(CHIP, &mut []), Err(I2cError::InvalidMessage));
    }

    fn write_then_read_back_by_each_shape_of_transfer() {
        wait_until_written();
        bus().write(CHIP, &[0x10, 1, 2, 3, 4]).unwrap();
        wait_until_written();
        let mut back = [0; 4];
        bus().write_read(CHIP, &[0x10], &mut back).unwrap();
        assert_eq!(back, [1, 2, 3, 4]);
        // Carrying on from where the last one got to.
        bus().write(CHIP, &[0x12]).unwrap();
        let mut one = [0];
        bus().read(CHIP, &mut one).unwrap();
        assert_eq!(one, [3]);
        let (mut two, mut three) = ([0; 1], [0; 2]);
        bus().transfer(CHIP, &mut [I2cMsg::Write(&[0x11]), I2cMsg::Read(&mut two), I2cMsg::Read(&mut three)]).unwrap();
        assert_eq!((two, three), ([2], [3, 4]));
    }

    fn what_was_on_the_wires_kept_to_the_rules() {
        bus().probe(CHIP).unwrap();
        assert_eq!(SIM.with_wires(|wires| wires.violations()), Ok(0));
    }
}

hermes::ktest_main!("i2c_sim");
