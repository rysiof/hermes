//! Sensors, as Zephyr's: find one by its devicetree label, fetch, and ask for a channel.
//!
//! ```ignore
//! let sensor = hermes::sensor::get("temp0").unwrap();
//! sensor.fetch()?;
//! let degrees = sensor.get(Channel::AmbientTemp)?;
//! ```

use hermes_drivers::sensor::SensorRef;
pub use hermes_kcore::sensor::{Attribute, Channel, Sensor, SensorError, SensorValue};

/// The sensor with this devicetree label or path, if it's started.
pub fn get(name: &str) -> Option<SensorRef> {
    let device = crate::device::get(name)?;
    device.is_ready().then(|| device.api::<SensorRef>().copied())?
}
