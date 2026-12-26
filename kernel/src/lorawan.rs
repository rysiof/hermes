//! LoRaWAN for an end device of class A, Zephyr's `LORAWAN` with `LORAWAN_REGION_EU868`: `hermes_crypto::lorawan`'s
//! MAC with a radio under it, which an application gives as a [`Radio`]. Joining and sending wait for the receive
//! windows, sleeping between. No LoRa radio is emulated anywhere this runs, so its tests' radio is a model: lines on a
//! board's second UART (`//tests/lorawan`), to a network server written from the specification, which the MAC alone
//! is held to as well (`//kernel/crypto:lorawan_ns_test`). See DESIGN.md §7.79 and §7.82.

pub use hermes_crypto::lorawan::{Device, Downlink, Identity, LoraError, MAX_FRAME, Windows};

use hermes_crypto::lorawan::MAX_DATA_RATE;

/// A LoRa radio, as the MAC needs one: a frame sent at a data rate, and one listened for in a window.
pub trait Radio {
    /// Sends `frame` at `data_rate` and `tx_power`, returning once it's off the air.
    fn transmit(&mut self, frame: &[u8], data_rate: u8, tx_power: u8);
    /// Opens a receive window for `window_ms` milliseconds, at `data_rate` (RX1's is the uplink's less the offset,
    /// RX2's the JoinAccept's): how long a frame was, if one came. It's called as the frame's preamble begins, give or
    /// take what this device's clock and the network's differ by, and the window is long enough to find one in: a radio
    /// takes about five symbols of it for that. Once it has, it's to go on past `window_ms` until the frame's over.
    fn receive(&mut self, out: &mut [u8], data_rate: u8, window_ms: u64) -> Option<usize>;
}

/// How long a window is listened for, for a preamble to be found: eight symbols of its data rate's, of the twelve and a
/// quarter there are, and no less than 100 ms.
fn window_ms(data_rate: u8) -> u64 {
    // EU868's DR0 to DR5 are SF12 to SF7 in 125 kHz, so a symbol is 32.8 ms down to 1. What's above is faster still.
    let spreading_factor = 12 - u32::from(data_rate.min(MAX_DATA_RATE));
    (8 * 1000 * (1 << spreading_factor) / 125_000).max(100)
}

/// Sleeps until `at`, in milliseconds since boot.
fn sleep_until(at: u64) {
    let now = crate::time::uptime_millis();
    if at > now {
        crate::time::sleep(at - now);
    }
}

/// The windows after a transmission that ended at `sent`, each with when it opens after it and the rate it listens at.
/// `take` is given what's heard. RX2 only opens if RX1 brought nothing meant for this end, by its address and MIC
/// (LoRaWAN 1.0.3 §3.3.3): another device's frame in RX1 doesn't lose the answer in RX2. With nothing taken, the
/// error is what was wrong with the last frame heard, if there was one.
fn windows<T>(
    radio: &mut impl Radio,
    sent: u64,
    [first, second]: [(u64, u8); 2],
    out: &mut [u8],
    mut take: impl FnMut(&mut [u8]) -> Result<T, LoraError>,
) -> Result<Option<T>, LoraError> {
    let mut last = Ok(None);
    for (after, rate) in [first, second] {
        sleep_until(sent + after);
        if let Some(length) = radio.receive(out, rate, window_ms(rate)) {
            match take(&mut out[..length]) {
                Ok(taken) => return Ok(Some(taken)),
                Err(error) => last = Err(error),
            }
        }
    }
    last
}

/// Joins by over-the-air activation, trying up to `attempts` times.
pub fn join(device: &mut Device, radio: &mut impl Radio, attempts: u32) -> Result<(), LoraError> {
    let mut last = LoraError::NotJoined;
    for _ in 0..attempts {
        let mut request = [0; 23];
        let times = device.join_request(&mut request)?;
        radio.transmit(&request, device.data_rate(), device.tx_power());
        let sent = crate::time::uptime_millis();
        let mut frame = [0; MAX_FRAME];
        // EU868's join windows are at the request's rate and at DR0.
        let rates = [(times.rx1, device.data_rate()), (times.rx2, 0)];
        match windows(radio, sent, rates, &mut frame, |heard| device.join_accept(heard)) {
            Ok(Some(())) => return Ok(()),
            Ok(None) => {}
            Err(error) => last = error,
        }
    }
    Err(last)
}

/// What came in an uplink's windows, from [`send`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Received {
    /// Its port, if it had a payload. MAC commands on port 0 aren't one: they've been done.
    pub port: Option<u8>,
    /// How much of the buffer given to [`send`] is its payload.
    pub length: usize,
    /// The network wants it acknowledged, which the next uplink does.
    pub confirmed: bool,
    /// The network has had the uplink, if that was confirmed.
    pub ack: bool,
}

/// Sends an uplink and listens in its windows: what came, its payload decrypted into `out`. Nothing, or nothing of
/// this device's, is `None`, and an error means nothing was sent. A confirmed uplink isn't sent again by this if
/// there's no `ack`.
pub fn send(
    device: &mut Device,
    radio: &mut impl Radio,
    port: u8,
    payload: &[u8],
    confirmed: bool,
    out: &mut [u8; MAX_FRAME],
) -> Result<Option<Received>, LoraError> {
    let mut frame = [0; MAX_FRAME];
    let (length, times) = device.uplink(port, payload, confirmed, &mut frame)?;
    radio.transmit(&frame[..length], device.data_rate(), device.tx_power());
    let sent = crate::time::uptime_millis();
    let (rx2_rate, offset) = device.rx_settings().unwrap_or((0, 0));
    let rates = [
        (times.rx1, device.data_rate().saturating_sub(offset)),
        (times.rx2, rx2_rate),
    ];
    let heard = windows(radio, sent, rates, out, |heard| {
        let whole = heard.len();
        let downlink = device.downlink(heard)?;
        let received = Received {
            port: downlink.port,
            length: downlink.payload.len(),
            confirmed: downlink.confirmed,
            ack: downlink.ack,
        };
        // The payload, which the MIC's four bytes follow, is moved to the front, where the caller looks.
        heard.copy_within(whole - 4 - received.length..whole - 4, 0);
        Ok(received)
    });
    Ok(heard.unwrap_or(None))
}
