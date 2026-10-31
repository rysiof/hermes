//! An AT24 EEPROM on the I2C bus its devicetree node is under, as Zephyr's `eeprom_at2x`.

use crate::bus::{BusLock, SetOnce, parent_api};
use crate::i2c::{I2cError, I2cRef};
use hermes_kcore::eeprom::{At24, At24Config, Eeprom, EepromError};

pub struct Chip {
    bus: SetOnce<I2cRef>,
    config: At24Config,
    // A request is many transfers, which are each safe by themselves. Someone else's write in the middle
    // of them would leave a mixture of the two, though, so a request has the chip to itself.
    requests: BusLock<()>,
}

impl Chip {
    pub const fn new(config: At24Config) -> Self {
        Self {
            bus: SetOnce::new(),
            config,
            requests: BusLock::new(()),
        }
    }

    pub fn start(&self, parent: &str) -> Result<(), i32> {
        self.bus.set(parent_api::<I2cRef>(parent)?);
        Ok(())
    }

    fn chip(&self) -> Result<At24<I2cRef>, EepromError> {
        let bus = *self.bus.get().ok_or(EepromError::Bus(I2cError::Device))?;
        Ok(At24::new(bus, self.config))
    }
}

impl Eeprom for Chip {
    fn size(&self) -> usize {
        self.config.size
    }

    fn read(&self, offset: usize, buffer: &mut [u8]) -> Result<(), EepromError> {
        let _request = self.requests.lock().ok_or(EepromError::Bus(I2cError::Busy))?;
        self.chip()?.read(offset, buffer)
    }

    fn write(&self, offset: usize, data: &[u8]) -> Result<(), EepromError> {
        let _request = self.requests.lock().ok_or(EepromError::Bus(I2cError::Busy))?;
        self.chip()?.write(offset, data)
    }
}

macro_rules! define_at24 {
    ($node:ident) => {
        pub mod $node {
            use super::*;
            use crate::eeprom::EepromRef;
            use hermes_dt::nodes::$node as node;
            use hermes_kcore::device::Device;
            use hermes_kcore::eeprom::polls_for;

            pub static CHIP: Chip = Chip::new(At24Config {
                address: node::REG_ADDR as u8,
                size: node::SIZE as usize,
                page_size: node::PAGESIZE as usize,
                address_width: node::ADDRESS_WIDTH as u8,
                read_only: node::READ_ONLY,
                polls: polls_for(node::TIMEOUT),
            });
            static API: EepromRef = &CHIP;

            fn init(_device: &'static Device) -> Result<(), i32> {
                CHIP.start(node::PARENT::PATH)
            }

            hermes_kcore::device_define!(
                pub DEVICE,
                node = hermes_dt::nodes::$node,
                level = PreKernel1,
                init = init,
                api = &API,
            );
        }
    };
}

hermes_dt::dt_foreach_okay_atmel_at24!(define_at24);
