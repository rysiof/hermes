//! EEPROMs. What one is and the AT24 protocol are in `hermes_kcore::eeprom`. An EEPROM's `api` in the
//! device model is an `EepromRef`.

pub use hermes_kcore::eeprom::{Eeprom, EepromError};

#[cfg(CONFIG_EEPROM_AT24)]
pub mod at24;

/// How to find an EEPROM, by its class alone.
pub type EepromRef = &'static (dyn Eeprom + Sync);
