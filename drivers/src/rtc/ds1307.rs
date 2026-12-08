//! Maxim's DS1307 on the I2C bus its devicetree node is under, `maxim,ds1307`, as Zephyr's `rtc_ds1307`: all of it
//! is `hermes_kcore::ds1307`'s. It has no alarm.

use super::{DateTime, Rtc, RtcError};
use crate::bus::{BusLock, SetOnce, parent_api};
use crate::i2c::I2cRef;
use hermes_kcore::ds1307::Ds1307;

pub struct Chip {
    bus: SetOnce<I2cRef>,
    address: u8,
    // Reading is two transfers, and setting the pointer between them is someone else's to spoil.
    requests: BusLock<()>,
}

impl Chip {
    pub const fn new(address: u8) -> Self {
        Self {
            bus: SetOnce::new(),
            address,
            requests: BusLock::new(()),
        }
    }

    pub fn start(&self, parent: &str) -> Result<(), i32> {
        const EIO: i32 = 5;
        self.bus.set(parent_api::<I2cRef>(parent)?);
        self.with(|chip| chip.init()).map_err(|_| -EIO)
    }

    fn with<R>(&self, f: impl FnOnce(Ds1307<I2cRef>) -> Result<R, RtcError>) -> Result<R, RtcError> {
        let _request = self.requests.lock().ok_or(RtcError::Io)?;
        let bus = *self.bus.get().ok_or(RtcError::Io)?;
        f(Ds1307::new(bus, self.address))
    }
}

impl Rtc for Chip {
    fn get_time(&self) -> Result<DateTime, RtcError> {
        self.with(|chip| chip.get_time())
    }

    fn set_time(&self, time: &DateTime) -> Result<(), RtcError> {
        self.with(|chip| chip.set_time(time))
    }
}

macro_rules! define_ds1307 {
    ($node:ident) => {
        pub mod $node {
            use super::*;
            use hermes_dt::nodes::$node as node;
            use hermes_kcore::device::Device;

            static RTC: Chip = Chip::new(node::REG_ADDR as u8);
            static API: &'static dyn Rtc = &RTC;

            fn init(_device: &'static Device) -> Result<(), i32> {
                RTC.start(node::PARENT::PATH)
            }

            hermes_kcore::device_define!(pub DEVICE, node = node, level = PostKernel, init = init, api = &API);
        }
    };
}

hermes_dt::dt_foreach_okay_maxim_ds1307!(define_ds1307);
