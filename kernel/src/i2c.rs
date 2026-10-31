//! I2C buses, as Zephyr's: find one by its devicetree label, and use it through `I2cBus`.
//!
//! ```ignore
//! let bus = hermes::i2c::get("i2c0").unwrap();
//! bus.write(0x48, &[1, 0x60])?;
//! let mut value = [0; 2];
//! bus.write_read(0x48, &[0], &mut value)?;
//! ```

use hermes_drivers::i2c::I2cRef;
pub use hermes_kcore::i2c::{I2cBus, I2cError, I2cMsg};

/// The bus with this devicetree label or path, if it's started.
pub fn get(name: &str) -> Option<I2cRef> {
    let device = crate::device::get(name)?;
    device.is_ready().then(|| device.api::<I2cRef>().copied())?
}
