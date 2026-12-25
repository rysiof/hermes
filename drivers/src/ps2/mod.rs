//! PS/2 ports, as Zephyr's `ps2` class. What a port is is in `hermes_kcore::ps2`, and the keyboard and the
//! mouse that sit on them are input devices, in `crate::input`.

pub use hermes_kcore::ps2::{Ps2, Ps2Callback, Ps2Error};

/// How to find a port, by its class alone.
pub type Ps2Ref = &'static dyn Ps2;

/// A failure as a device's `init` reports it.
pub fn errno(error: Ps2Error) -> i32 {
    const EIO: i32 = 5;
    const EBUSY: i32 = 16;
    const ENODEV: i32 = 19;
    const ENOTSUP: i32 = 134;
    const ETIMEDOUT: i32 = 116;
    -match error {
        Ps2Error::Busy => EBUSY,
        Ps2Error::Timeout => ETIMEDOUT,
        Ps2Error::NoDevice => ENODEV,
        Ps2Error::Device => EIO,
        Ps2Error::Unsupported => ENOTSUP,
    }
}

#[cfg(CONFIG_PS2_I8042)]
pub mod i8042;
