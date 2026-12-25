//! Input devices, as Zephyr's: find one by its devicetree label, and ask it for events.

use hermes_drivers::input::InputRef;
pub use hermes_kcore::input::{
    BTN_LEFT, BTN_MIDDLE, BTN_RIGHT, EV_KEY, EV_REL, EV_SYN, Event, InputDevice, InputError, KEY_A, KEY_B, KEY_POWER,
    REL_WHEEL, REL_X, REL_Y,
};

/// What's labelled this in the devicetree, if it's started. USB keyboards, which no devicetree has, are
/// `usbkbd0` and `usbkbd1`.
pub fn get(name: &str) -> Option<InputRef> {
    #[cfg(CONFIG_USBH_HID)]
    if let Some(nth) = name.strip_prefix("usbkbd").and_then(|nth| nth.parse().ok()) {
        return crate::usb::keyboard(nth);
    }
    let device = crate::device::get(name)?;
    device.is_ready().then(|| device.api::<InputRef>().copied())?
}
