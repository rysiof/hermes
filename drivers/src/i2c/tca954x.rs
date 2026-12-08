//! TI's TCA9546A and TCA9548A I2C switches, `ti,tca9546a` and `ti,tca9548a`, as Zephyr's `i2c_tca954x`: how they're
//! driven is `hermes_kcore::i2c::tca954x`'s. The switch is a device on the bus its node is under, and each channel a
//! bus of its own, a child node whose `reg` is its number: `hermes,tca954x-channel`, where Zephyr's have no
//! compatible of their own, being its binding's children, as here a node has to have one to be found.

use crate::bus::{BusLock, SetOnce, parent_api};
use crate::i2c::I2cRef;
use hermes_kcore::i2c::tca954x::Switch;
use hermes_kcore::i2c::{I2cBus, I2cError, I2cMsg};

pub struct Mux {
    parent: SetOnce<I2cRef>,
    // One channel's transfer at a time, as the switch is the same for all of them.
    switch: BusLock<Switch>,
}

/// How a channel finds its switch, which is its parent's `api`.
pub type MuxRef = &'static Mux;

impl Mux {
    pub const fn new(address: u8, channels: u8) -> Self {
        Self {
            parent: SetOnce::new(),
            switch: BusLock::new(Switch::new(address, channels)),
        }
    }

    pub fn start(&self, parent: &str) -> Result<(), i32> {
        const EIO: i32 = 5;
        let bus = parent_api::<I2cRef>(parent)?;
        self.parent.set(bus);
        let mut switch = self.switch.lock().ok_or(-EIO)?;
        switch.init(*bus).map_err(|_| -EIO)
    }

    fn transfer(&self, channel: u8, address: u8, messages: &mut [I2cMsg]) -> Result<(), I2cError> {
        let parent = *self.parent.get().ok_or(I2cError::Device)?;
        let mut switch = self.switch.lock().ok_or(I2cError::Busy)?;
        switch.transfer(parent, channel, address, messages)
    }
}

pub struct Channel {
    mux: SetOnce<Mux>,
    channel: u8,
}

impl Channel {
    pub const fn new(channel: u8) -> Self {
        Self {
            mux: SetOnce::new(),
            channel,
        }
    }

    pub fn start(&self, parent: &str) -> Result<(), i32> {
        self.mux.set(*parent_api::<MuxRef>(parent)?);
        Ok(())
    }
}

impl I2cBus for Channel {
    fn transfer(&self, address: u8, messages: &mut [I2cMsg]) -> Result<(), I2cError> {
        let mux = self.mux.get().ok_or(I2cError::Device)?;
        mux.transfer(self.channel, address, messages)
    }
}

macro_rules! define_switch {
    ($node:ident, $channels:expr) => {
        pub mod $node {
            use super::*;
            use hermes_dt::nodes::$node as node;
            use hermes_kcore::device::Device;

            pub static MUX: Mux = Mux::new(node::REG_ADDR as u8, $channels);
            static API: MuxRef = &MUX;

            fn init(_device: &'static Device) -> Result<(), i32> {
                MUX.start(node::PARENT::PATH)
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

// Each unused where no switch of its kind is enabled.
#[allow(unused_macros)]
macro_rules! define_tca9546a {
    ($node:ident) => {
        define_switch!($node, 4);
    };
}

#[allow(unused_macros)]
macro_rules! define_tca9548a {
    ($node:ident) => {
        define_switch!($node, 8);
    };
}

hermes_dt::dt_foreach_okay_ti_tca9546a!(define_tca9546a);
hermes_dt::dt_foreach_okay_ti_tca9548a!(define_tca9548a);

macro_rules! define_channel {
    ($node:ident) => {
        pub mod $node {
            use super::*;
            use hermes_dt::nodes::$node as node;
            use hermes_kcore::device::Device;

            pub static BUS: Channel = Channel::new(node::REG_ADDR as u8);
            static API: I2cRef = &BUS;

            fn init(_device: &'static Device) -> Result<(), i32> {
                BUS.start(node::PARENT::PATH)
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

hermes_dt::dt_foreach_okay_hermes_tca954x_channel!(define_channel);
