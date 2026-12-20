//! LoRaWAN for an end device of class A, Zephyr's `LORAWAN` with `LORAWAN_REGION_EU868`: `hermes_crypto::lorawan`'s
//! MAC with a radio under it, which an application gives as a [`Radio`]. Joining and sending wait for the receive
//! windows, sleeping between. No LoRa radio is emulated anywhere this runs, so this half is only compiled: the MAC is
//! held to a network server written from the specification over a modelled radio (`//kernel/crypto:lorawan_ns_test`).
//! See DESIGN.md §7.79.

pub use hermes_crypto::lorawan::{Device, Downlink, Identity, LoraError, MAX_FRAME, Windows};

/// A LoRa radio, as the MAC needs one: a frame sent at a data rate, and one listened for in a window.
pub trait Radio {
    /// Sends `frame` at `data_rate` and `tx_power`, returning once it's off the air.
    fn transmit(&mut self, frame: &[u8], data_rate: u8, tx_power: u8);
    /// Listens for a frame starting in the next `window_ms` milliseconds, at `data_rate` (RX1's is the uplink's
    /// less the offset, RX2's the JoinAccept's): how long it was, if one came.
    fn receive(&mut self, out: &mut [u8], data_rate: u8, window_ms: u64) -> Option<usize>;
}

/// How long a window is listened for, for a preamble to begin.
const WINDOW_MS: u64 = 100;

/// Sleeps until `at`, in milliseconds since boot.
fn sleep_until(at: u64) {
    let now = crate::time::uptime_millis();
    if at > now {
        crate::time::sleep(at - now);
    }
}

/// RX1 and RX2 after a transmission that ended at `sent`: the frame heard, if any, and its length.
fn windows(
    radio: &mut impl Radio,
    sent: u64,
    windows: Windows,
    rx1_rate: u8,
    rx2_rate: u8,
    out: &mut [u8],
) -> Option<usize> {
    sleep_until(sent + windows.rx1);
    if let Some(length) = radio.receive(out, rx1_rate, WINDOW_MS) {
        return Some(length);
    }
    sleep_until(sent + windows.rx2);
    radio.receive(out, rx2_rate, WINDOW_MS)
}

/// Joins by over-the-air activation, trying up to `attempts` times.
pub fn join(device: &mut Device, radio: &mut impl Radio, attempts: u32) -> Result<(), LoraError> {
    let mut last = LoraError::NotJoined;
    for _ in 0..attempts {
        let mut request = [0; 23];
        let times = device.join_request(&mut request)?;
        radio.transmit(&request, device.data_rate(), device.tx_power());
        let sent = crate::time::uptime_millis();
        let mut frame = [0; 33];
        // EU868's join windows are at DR0 both.
        if let Some(length) = windows(radio, sent, times, device.data_rate(), 0, &mut frame) {
            match device.join_accept(&mut frame[..length]) {
                Ok(()) => return Ok(()),
                Err(error) => last = error,
            }
        }
    }
    Err(last)
}

/// Sends an uplink and listens in its windows: what came, decrypted into `out`, as (port, length, confirmed).
pub fn send(
    device: &mut Device,
    radio: &mut impl Radio,
    port: u8,
    payload: &[u8],
    confirmed: bool,
    out: &mut [u8; MAX_FRAME],
) -> Result<Option<(Option<u8>, usize)>, LoraError> {
    let mut frame = [0; MAX_FRAME];
    let (length, times) = device.uplink(port, payload, confirmed, &mut frame)?;
    radio.transmit(&frame[..length], device.data_rate(), device.tx_power());
    let sent = crate::time::uptime_millis();
    let (rx2_rate, offset) = device.rx_settings().unwrap_or((0, 0));
    let rx1_rate = device.data_rate().saturating_sub(offset);
    let Some(heard) = windows(radio, sent, times, rx1_rate, rx2_rate, out) else {
        return Ok(None);
    };
    let downlink = device.downlink(&mut out[..heard])?;
    let (port, count) = (downlink.port, downlink.payload.len());
    // The payload's moved to the front, where the caller looks.
    let start = heard - 4 - count;
    out.copy_within(start..start + count, 0);
    Ok(Some((port, count)))
}
