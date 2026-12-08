//! NXP's PCA9554 on the I2C bus its devicetree node is under, `nxp,pca9554`, as Zephyr's `gpio_pca_series` has
//! it: all its decisions are `hermes_kcore::gpio::pca95xx`'s. Its interrupt line isn't here, as QEMU's model has
//! none, so neither interrupts nor callbacks are. Each request is a transfer or two, which a handler can't wait
//! for: from one, a port that's in use is `Busy`.

use crate::bus::{BusLock, SetOnce, parent_api};
use crate::i2c::I2cRef;
use hermes_kcore::gpio::pca95xx::{PINS, Pca9554};
use hermes_kcore::gpio::{CallbackId, GpioError, GpioHandler, GpioPort, PinConfig, PinInterrupt};

pub struct Port {
    bus: SetOnce<I2cRef>,
    inner: BusLock<Pca9554>,
}

impl Port {
    pub const fn new(address: u8) -> Self {
        Self {
            bus: SetOnce::new(),
            inner: BusLock::new(Pca9554::new(address)),
        }
    }

    pub fn start(&self, parent: &str) -> Result<(), i32> {
        const EIO: i32 = 5;
        self.bus.set(parent_api::<I2cRef>(parent)?);
        self.with(|part, bus| part.init(bus)).map_err(|_| -EIO)
    }

    fn with<R>(&self, f: impl FnOnce(&mut Pca9554, I2cRef) -> Result<R, GpioError>) -> Result<R, GpioError> {
        let bus = *self.bus.get().ok_or(GpioError::Io)?;
        let mut part = self.inner.lock().ok_or(GpioError::Busy)?;
        f(&mut part, bus)
    }
}

impl GpioPort for Port {
    fn pin_count(&self) -> u8 {
        PINS
    }

    fn configure(&self, pin: u8, config: PinConfig) -> Result<(), GpioError> {
        self.with(|part, bus| part.configure(bus, pin, config))
    }

    fn set(&self, pin: u8, active: bool) -> Result<(), GpioError> {
        self.with(|part, bus| part.set(bus, pin, active))
    }

    fn get(&self, pin: u8) -> Result<bool, GpioError> {
        self.with(|part, bus| part.get(bus, pin))
    }

    fn toggle(&self, pin: u8) -> Result<(), GpioError> {
        self.with(|part, bus| part.toggle(bus, pin))
    }

    fn interrupt_configure(&self, pin: u8, mode: PinInterrupt) -> Result<(), GpioError> {
        if pin >= PINS {
            return Err(GpioError::InvalidPin);
        }
        match mode {
            PinInterrupt::Disabled => Ok(()),
            _ => Err(GpioError::Unsupported),
        }
    }

    fn add_callback(&self, _pins: u32, _handler: GpioHandler, _arg: usize) -> Result<CallbackId, GpioError> {
        Err(GpioError::Unsupported)
    }

    fn remove_callback(&self, _id: CallbackId) -> Result<(), GpioError> {
        Err(GpioError::NoSuchCallback)
    }
}

macro_rules! define_pca9554 {
    ($node:ident) => {
        pub mod $node {
            use super::*;
            use crate::gpio::GpioRef;
            use hermes_dt::nodes::$node as node;
            use hermes_kcore::device::Device;

            pub static PORT: Port = Port::new(node::REG_ADDR as u8);
            static API: GpioRef = &PORT;

            fn init(_device: &'static Device) -> Result<(), i32> {
                PORT.start(node::PARENT::PATH)
            }

            hermes_kcore::device_define!(
                pub DEVICE,
                node = hermes_dt::nodes::$node,
                level = PostKernel,
                init = init,
                api = &API,
            );
        }
    };
}

hermes_dt::dt_foreach_okay_nxp_pca9554!(define_pca9554);
