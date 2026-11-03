//! Quadrature decoders, as a class: find one by its devicetree label, and fetch where it is and how fast
//! it's going. Zephyr has these as sensors; see `hermes_kcore::qdec` for why not here.
//!
//! ```ignore
//! let encoder = hermes::qdec::get("qdec0").unwrap();
//! let sample = encoder.fetch()?;
//! println!("{} degrees at {} rpm", sample.rotation.as_milli() / 1000, sample.rpm.as_milli() / 1000);
//! ```

use hermes_drivers::qdec::QdecRef;
pub use hermes_kcore::qdec::{Qdec, QdecError, Sample};

/// The decoder with this devicetree label or path, if it's started.
pub fn get(name: &str) -> Option<QdecRef> {
    let device = crate::device::get(name)?;
    device.is_ready().then(|| device.api::<QdecRef>().copied())?
}
