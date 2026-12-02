//! A central that pairs with a heart-rate sensor, Zephyr's peripheral_hr, by LE Secure Connections, encrypts with the
//! key, gives the sensor its identity and bonds, and is notified, encrypted, by Zephyr's controller on Renode's model
//! of the nRF52840's CCM. Then it changes the key, by pausing encryption and starting it again, and is notified on;
//! and after it's disconnected and come back, encrypts with the bond, with no pairing. What goes on air is decrypted
//! by the air check with the key printed here. See docs/DESIGN.md §7.67. One case, as the steps have to be in order.
#![no_std]
#![no_main]

use hermes::bluetooth::{self, ConnParams, Event, Found, Service, Uuid, client, find_characteristic, gap};
use hermes::println;

static NONE: [Service; 0] = [];
const PARAMS: ConnParams = ConnParams {
    interval: 24,
    latency: 0,
    timeout: 400,
};

fn print_ltk(ltk: &[u8; 16]) {
    let mut hex = [0u8; 32];
    for (i, b) in ltk.iter().enumerate() {
        hex[2 * i] = b"0123456789abcdef"[usize::from(b >> 4)];
        hex[2 * i + 1] = b"0123456789abcdef"[usize::from(b & 15)];
    }
    println!("air-check ltk: {}", core::str::from_utf8(&hex).unwrap());
}

fn connect() -> bluetooth::Address {
    bluetooth::scan(true, 60, 30, true).unwrap();
    let peer = loop {
        match bluetooth::next_event(10_000) {
            Some(Event::AdvReport {
                kind: 0x00,
                address,
                data,
                ..
            }) if gap::has_uuid16(data.as_slice(), 0x180d) => {
                break address;
            }
            Some(_) => {}
            None => panic!("no sensor"),
        }
    };
    bluetooth::stop_scan().unwrap();
    bluetooth::connect(peer, PARAMS).unwrap();
    assert!(matches!(
        bluetooth::wait_for(10_000, |e| matches!(e, Event::Connected { .. })),
        Some(Event::Connected { .. })
    ));
    peer
}

/// Subscribes to the heart rate, and waits for `count` notifications, encrypted.
fn subscribe(count: usize) {
    let (start, end) = client::discover_service(Uuid::U16(0x180d)).unwrap();
    let chars = client::discover_characteristics(start, end).unwrap();
    let (measurement, _) = find_characteristic(chars.iter(), Uuid::U16(0x2a37)).unwrap();
    let next = chars
        .iter()
        .filter_map(|f| match f {
            Found::Characteristic { declaration, .. } if declaration > measurement => Some(declaration - 1),
            _ => None,
        })
        .min()
        .unwrap_or(end);
    let descriptors = client::discover_descriptors(measurement + 1, next).unwrap();
    let cccd = bluetooth::cccd_of(descriptors.iter(), measurement).unwrap();
    client::subscribe(cccd, true, false).unwrap();
    notified(count);
}

fn notified(count: usize) {
    for _ in 0..count {
        assert!(matches!(
            bluetooth::wait_for(5_000, |e| matches!(e, Event::Notification { .. })),
            Some(Event::Notification { .. })
        ));
        assert!(bluetooth::is_encrypted());
    }
}

fn disconnect() {
    bluetooth::disconnect(0x13).unwrap();
    let e = bluetooth::wait_for(5_000, |e| matches!(e, Event::Disconnected { .. }));
    assert_eq!(e, Some(Event::Disconnected { reason: 0x16 }));
}

hermes::ktest! {
    fn pairs_bonds_changes_the_key_and_encrypts_again_from_the_bond() {
        bluetooth::enable(&NONE).unwrap();
        let peer = connect();
        bluetooth::pair().unwrap();
        assert_eq!(bluetooth::wait_for(20_000, |e| matches!(e, Event::Paired { .. })), Some(Event::Paired { result: Ok(()) }));
        let ltk = bluetooth::ltk().unwrap();
        print_ltk(&ltk);
        assert_eq!(bluetooth::wait_for(5_000, |e| matches!(e, Event::Encrypted { .. })), Some(Event::Encrypted { result: Ok(()) }));
        // Zephyr, with no privacy, gives no identity of its own; it takes this one's.
        let Some(Event::Bonded { bond }) = bluetooth::wait_for(5_000, |e| matches!(e, Event::Bonded { .. })) else {
            panic!("not bonded");
        };
        assert_eq!((bond.peer, bond.ltk, bond.peer_irk), (peer, ltk, None));
        subscribe(2);

        // Asked again while encrypted, with a bond: the key's changed, LL_PAUSE_ENC_REQ first.
        bluetooth::pair().unwrap();
        assert_eq!(bluetooth::wait_for(5_000, |e| matches!(e, Event::Encrypted { .. })), Some(Event::Encrypted { result: Ok(()) }));
        notified(2);
        disconnect();

        // Back, and encrypted from the bond: an Encrypted with no Paired before it.
        connect();
        bluetooth::pair().unwrap();
        let e = bluetooth::wait_for(10_000, |e| matches!(e, Event::Paired { .. } | Event::Encrypted { .. }));
        assert_eq!(e, Some(Event::Encrypted { result: Ok(()) }));
        subscribe(2);
        disconnect();
    }
}

hermes::ktest_main!("encryption_central");
