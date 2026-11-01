//! MDIO, as Zephyr's: find a bus by its devicetree label.

use hermes_drivers::mdio::MdioRef;
pub use hermes_kcore::mdio::{
    ABSENT, Mdio, MdioError, REGISTER_ADVERTISE, REGISTER_CONTROL, REGISTER_ID_1, REGISTER_ID_2, REGISTER_STATUS,
    find_phy,
};

/// What's labelled this in the devicetree, if it's started.
pub fn get(name: &str) -> Option<MdioRef> {
    let device = crate::device::get(name)?;
    device.is_ready().then(|| device.api::<MdioRef>().copied())?
}
