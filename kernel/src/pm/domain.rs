//! Power domains. The devicetree says who supplies whom:
//!
//! ```text
//! radio_pd: radio-pd { compatible = "hermes,sim-power-domain"; #power-domain-cells = <0>; };
//! radio: radio { compatible = "vendor,radio"; power-domains = <&radio_pd>; };
//! ```
//!
//! A domain is a device like any other, whose driver's callback really switches the power. These
//! work on anything, as a device with nothing below it is a domain of one.

use super::PmError;
use super::device::{index_of, operation};
use crate::device::Device;
use hermes_kcore::pm::tree;

/// Takes the power away from a device and everything below it, deepest first, each being suspended
/// and told. Fails with `Busy` if anything there has a usage count. If a driver fails, everything
/// comes back as it was, and that's the error returned.
pub fn turn_off(device: &'static Device) -> Result<(), PmError> {
    let index = index_of(device)?;
    operation(|devices| tree::turn_off(devices, index))
}

/// Makes a device active, with power, along with the domains above it. Whatever was active or
/// suspended below it when power went comes back that way. Anything turned off on its own stays off.
pub fn turn_on(device: &'static Device) -> Result<(), PmError> {
    let index = index_of(device)?;
    operation(|devices| tree::turn_on(devices, index))
}
