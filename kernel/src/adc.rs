//! ADCs, as Zephyr's: find one by its devicetree label, set up its channels, and read a sequence.
//!
//! ```ignore
//! let adc = hermes::adc::get("adc0").unwrap();
//! adc.channel_setup(&ChannelConfig { channel: 0, gain: Gain::ONE, reference: Reference::Internal })?;
//! let mut out = [0; 1];
//! adc.read(&mut Sequence { channels: 1, resolution: 12, oversampling: 0, buffer: &mut out })?;
//! ```

use hermes_drivers::adc::AdcRef;
pub use hermes_kcore::adc::{Adc, AdcError, ChannelConfig, Gain, Reference, Sequence, raw_to_millivolts};

/// The ADC with this devicetree label or path, if it's started.
pub fn get(name: &str) -> Option<AdcRef> {
    let device = crate::device::get(name)?;
    device.is_ready().then(|| device.api::<AdcRef>().copied())?
}
