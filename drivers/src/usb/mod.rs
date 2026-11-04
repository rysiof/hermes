//! USB host controllers, Zephyr's `uhc`. What a controller is told and when is `hermes_kcore::usb::xhci`;
//! what's here finds one on PCI, gives it its registers and memory, and points its interrupt somewhere.

#[cfg(CONFIG_UHC_XHCI)]
pub mod xhci;
