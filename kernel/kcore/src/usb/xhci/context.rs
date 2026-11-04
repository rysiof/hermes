//! Slot and endpoint contexts, section 6.2: what the controller's told of a device and its endpoints, in an
//! input context, and what it keeps in the device's output context. Contexts are 32 or 64 bytes, as the
//! controller's CSZ says, with only the first 32 used either way.

use crate::usb::Speed;
use crate::usb::desc::{Endpoint, TransferKind};

/// The words of a slot context.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct SlotContext {
    pub route: u32,
    pub speed: u8,
    pub hub: bool,
    /// The last endpoint context that's valid, by Device Context Index.
    pub entries: u8,
    pub root_port: u8,
    pub ports: u8,
}

/// The PORTSC speed value for each speed, which the slot context uses too.
pub const fn speed_id(speed: Speed) -> u8 {
    match speed {
        Speed::Full => 1,
        Speed::Low => 2,
        Speed::High => 3,
        Speed::Super => 4,
    }
}

pub const fn speed_from_id(id: u32) -> Option<Speed> {
    match id {
        1 => Some(Speed::Full),
        2 => Some(Speed::Low),
        3 => Some(Speed::High),
        4 | 5 => Some(Speed::Super),
        _ => None,
    }
}

impl SlotContext {
    pub fn words(&self) -> [u32; 4] {
        [
            self.route & 0xf_ffff
                | u32::from(self.speed) << 20
                | u32::from(self.hub) << 26
                | u32::from(self.entries) << 27,
            u32::from(self.root_port) << 16 | u32::from(self.ports) << 24,
            0,
            0,
        ]
    }
}

pub const TYPE_CONTROL: u32 = 4;
const TYPE_ISOCH_OUT: u32 = 1;
const TYPE_BULK_OUT: u32 = 2;
const TYPE_INTERRUPT_OUT: u32 = 3;
const TYPE_ISOCH_IN: u32 = 5;
const TYPE_BULK_IN: u32 = 6;
const TYPE_INTERRUPT_IN: u32 = 7;
/// Retries on transaction errors before the endpoint halts.
const ERROR_COUNT: u32 = 3;

/// An endpoint's Device Context Index: 1 for EP0, and then two a number, OUT then IN.
pub const fn dci(address: u8) -> u8 {
    let number = address & 0x0f;
    if number == 0 { 1 } else { number * 2 + (address >> 7) }
}

/// The interval a periodic endpoint is polled at, as the exponent of 125 µs the controller takes.
pub fn interval(endpoint: &Endpoint, speed: Speed) -> u8 {
    match (endpoint.kind, speed) {
        (TransferKind::Bulk | TransferKind::Control, _) => 0,
        // In microframes already, as 2^(bInterval - 1).
        (_, Speed::High | Speed::Super) | (TransferKind::Isochronous, _) => endpoint.interval.clamp(1, 16) - 1,
        // In frames, so the nearest power of two of eight times it, below it.
        (TransferKind::Interrupt, Speed::Low | Speed::Full) => {
            let microframes = u32::from(endpoint.interval.max(1)) * 8;
            (31 - microframes.leading_zeros()).clamp(3, 10) as u8
        }
    }
}

/// An endpoint context's words, with its ring at `dequeue`, cycle state in bit 0.
pub fn endpoint_words(endpoint: &Endpoint, speed: Speed, dequeue: u64) -> [u32; 5] {
    let kind = match (endpoint.kind, endpoint.is_in()) {
        (TransferKind::Control, _) => TYPE_CONTROL,
        (TransferKind::Isochronous, false) => TYPE_ISOCH_OUT,
        (TransferKind::Bulk, false) => TYPE_BULK_OUT,
        (TransferKind::Interrupt, false) => TYPE_INTERRUPT_OUT,
        (TransferKind::Isochronous, true) => TYPE_ISOCH_IN,
        (TransferKind::Bulk, true) => TYPE_BULK_IN,
        (TransferKind::Interrupt, true) => TYPE_INTERRUPT_IN,
    };
    let periodic = matches!(endpoint.kind, TransferKind::Interrupt | TransferKind::Isochronous);
    let max_packet = u32::from(endpoint.max_packet);
    // What the controller budgets for: a packet for periodic endpoints, a page for bulk, 8 for control.
    let average = match endpoint.kind {
        TransferKind::Control => 8,
        TransferKind::Bulk => 3072,
        _ => max_packet,
    };
    let esit = if periodic { max_packet } else { 0 };
    [
        u32::from(interval(endpoint, speed)) << 16,
        ERROR_COUNT << 1 | kind << 3 | max_packet << 16,
        dequeue as u32,
        (dequeue >> 32) as u32,
        average | esit << 16,
    ]
}

/// EP0, before its descriptor's been read.
pub fn control_endpoint(max_packet: u16) -> Endpoint {
    Endpoint {
        address: 0,
        kind: TransferKind::Control,
        max_packet,
        interval: 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn endpoint(address: u8, kind: TransferKind, max_packet: u16, interval: u8) -> Endpoint {
        Endpoint {
            address,
            kind,
            max_packet,
            interval,
        }
    }

    #[test]
    fn device_context_indexes() {
        assert_eq!(dci(0x00), 1);
        assert_eq!(dci(0x80), 1);
        assert_eq!(dci(0x01), 2);
        assert_eq!(dci(0x81), 3);
        assert_eq!(dci(0x02), 4);
        assert_eq!(dci(0x8f), 31);
    }

    #[test]
    fn intervals() {
        // A full speed keyboard asking for 10 ms is polled every 8.
        let keyboard = endpoint(0x81, TransferKind::Interrupt, 8, 10);
        assert_eq!(interval(&keyboard, Speed::Full), 6);
        assert_eq!(interval(&endpoint(0x81, TransferKind::Interrupt, 8, 1), Speed::Full), 3);
        assert_eq!(
            interval(&endpoint(0x81, TransferKind::Interrupt, 8, 255), Speed::Low),
            10
        );
        // A high speed one says its exponent.
        assert_eq!(interval(&endpoint(0x81, TransferKind::Interrupt, 8, 4), Speed::High), 3);
        assert_eq!(interval(&endpoint(0x81, TransferKind::Bulk, 512, 0), Speed::High), 0);
    }

    #[test]
    fn endpoint_contexts() {
        let words = endpoint_words(&endpoint(0x81, TransferKind::Bulk, 512, 0), Speed::High, 0x1_2345_6781);
        assert_eq!(words[1], 3 << 1 | 6 << 3 | 512 << 16);
        assert_eq!((words[2], words[3]), (0x2345_6781, 1));
        let words = endpoint_words(&control_endpoint(64), Speed::High, 0x1000 | 1);
        assert_eq!(words[1], 3 << 1 | 4 << 3 | 64 << 16);
        assert_eq!(words[4], 8);
        let words = endpoint_words(&endpoint(0x02, TransferKind::Interrupt, 8, 10), Speed::Full, 0);
        assert_eq!(words[1] >> 3 & 7, 3);
        assert_eq!(words[4], 8 | 8 << 16);
    }

    #[test]
    fn slot_contexts() {
        let slot = SlotContext {
            route: 0x13,
            speed: speed_id(Speed::Full),
            hub: true,
            entries: 3,
            root_port: 2,
            ports: 8,
        };
        assert_eq!(
            slot.words(),
            [0x13 | 1 << 20 | 1 << 26 | 3 << 27, 2 << 16 | 8 << 24, 0, 0]
        );
        assert_eq!(speed_from_id(3), Some(Speed::High));
        assert_eq!(speed_from_id(0), None);
    }
}
