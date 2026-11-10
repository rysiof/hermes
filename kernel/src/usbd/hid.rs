//! A HID keyboard, `USBD_HID_SUPPORT`, as Zephyr's `usbd_hid` with a boot keyboard's report descriptor:
//! reports wait in a queue of `USBD_HID_IN_BUF_COUNT` for the host's polls.

use super::{lock, wait_until};
pub use hermes_kcore::usbd::hid::{BOOT_PROTOCOL, REPORT_LENGTH, REPORT_PROTOCOL};

pub(crate) type Keyboard = hermes_kcore::usbd::hid::Keyboard<{ hermes_config::USBD_HID_IN_BUF_COUNT as usize }>;

/// Queues a report for the host, waiting up to `millis` for room; says whether it went in.
pub fn submit(report: [u8; REPORT_LENGTH], millis: u64) -> bool {
    wait_until(millis, |stack| stack.functions.keyboard.submit(report))
}

/// A key, by its HID usage, with these modifiers; `None` lets every key go.
pub fn keys(modifiers: u8, usage: Option<u8>) -> [u8; REPORT_LENGTH] {
    Keyboard::keys(modifiers, usage)
}

/// Waits up to `millis` for the host to have taken every report.
pub fn flush(millis: u64) -> bool {
    wait_until(millis, |stack| stack.functions.keyboard.queued() == 0)
}

/// The LEDs, as the host last set them: bit 0 Num Lock, 1 Caps Lock, 2 Scroll Lock.
pub fn leds() -> u8 {
    lock().functions.keyboard.leds()
}

/// The protocol the host asked for: [`BOOT_PROTOCOL`] or [`REPORT_PROTOCOL`].
pub fn protocol() -> u8 {
    lock().functions.keyboard.protocol()
}
