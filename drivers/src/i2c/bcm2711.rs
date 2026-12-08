//! Broadcom's BSC I2C controllers, `brcm,bcm2711-i2c`, as Zephyr's `i2c_bcm2711`, but polled: how they're driven is
//! `hermes_kcore::i2c::bsc`, which also says what they can't do. Their clock divider is from the core clock the
//! node's `clocks` names, at its `clock-frequency`.

use crate::bus::{BusLock, Mmio};
use hermes_kcore::i2c::bsc::Bsc;
use hermes_kcore::i2c::{I2cBus, I2cError, I2cMsg};

/// Looks at the status register this many times for a byte, a little over a hundred milliseconds of them on the
/// Pi, which at 100 kHz is a thousand bytes' time.
const POLLS: u32 = 1_000_000;

pub struct Bus {
    inner: BusLock<Bsc<Mmio>>,
}

impl Bus {
    pub const fn new(base: usize) -> Self {
        Self {
            inner: BusLock::new(Bsc::new(Mmio(base), POLLS)),
        }
    }

    pub fn init(&self, core_hz: u32, bitrate: u32) -> Result<(), I2cError> {
        self.inner.lock().ok_or(I2cError::Busy)?.init(core_hz, bitrate);
        Ok(())
    }
}

impl I2cBus for Bus {
    fn transfer(&self, address: u8, messages: &mut [I2cMsg]) -> Result<(), I2cError> {
        self.inner.lock().ok_or(I2cError::Busy)?.transfer(address, messages)
    }
}

macro_rules! define_bcm2711_i2c {
    ($node:ident) => {
        pub mod $node {
            use super::*;
            use crate::i2c::I2cRef;
            use hermes_dt::nodes::$node as node;
            use hermes_kcore::device::Device;

            pub static BUS: Bus = Bus::new(node::REG_ADDR);
            static API: I2cRef = &BUS;

            fn init(_device: &'static Device) -> Result<(), i32> {
                BUS.init(node::CLOCKS::CLOCK_FREQUENCY, node::CLOCK_FREQUENCY)
                    .map_err(|_| -16)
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

hermes_dt::dt_foreach_okay_brcm_bcm2711_i2c!(define_bcm2711_i2c);
