//! EEPROMs, as Zephyr's: find one by its devicetree label, and use it through `Eeprom`.
//!
//! ```ignore
//! let chip = hermes::eeprom::get("eeprom0").unwrap();
//! chip.write(0, b"hello")?;   // back when it's finished, however many pages that takes
//! ```

use hermes_drivers::eeprom::EepromRef;
pub use hermes_kcore::eeprom::{Eeprom, EepromError};

/// The EEPROM with this devicetree label or path, if it's started.
pub fn get(name: &str) -> Option<EepromRef> {
    let device = crate::device::get(name)?;
    device.is_ready().then(|| device.api::<EepromRef>().copied())?
}
