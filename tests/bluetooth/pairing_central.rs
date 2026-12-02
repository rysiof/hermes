//! A central that finds a heart-rate sensor, connects and pairs by LE Secure Connections and Just Works: Zephyr's
//! peripheral_hr, or `pairing_peripheral`. Each end checks the other's DHKey check, so a key agreed is one both
//! made, and the link's encrypted with it: see docs/DESIGN.md §7.49 and §7.67. One case, as the steps have to be in
//! order and cases needn't be.
#![no_std]
#![no_main]

use hermes::bluetooth::{self, ConnParams, Event, Service, gap};

static NONE: [Service; 0] = [];
const PARAMS: ConnParams = ConnParams {
    interval: 24,
    latency: 0,
    timeout: 400,
};

hermes::ktest! {
    fn connects_pairs_by_just_works_and_disconnects() {
        bluetooth::enable(&NONE).unwrap();
        bluetooth::scan(true, 60, 30, true).unwrap();
        let peer = loop {
            match bluetooth::next_event(10_000) {
                Some(Event::AdvReport { kind: 0x00, address, data, .. }) if gap::has_uuid16(data.as_slice(), 0x180d) => {
                    break address;
                }
                Some(_) => {}
                None => panic!("no sensor"),
            }
        };
        bluetooth::stop_scan().unwrap();
        bluetooth::connect(peer, PARAMS).unwrap();
        let Some(Event::Connected { conn, .. }) = bluetooth::wait_for(10_000, |e| matches!(e, Event::Connected { .. })) else {
            panic!("not connected");
        };

        bluetooth::pair(conn).unwrap();
        let e = bluetooth::wait_for(20_000, |e| matches!(e, Event::Paired { .. }));
        assert_eq!(e, Some(Event::Paired { conn, result: Ok(()) }));
        assert!(bluetooth::ltk(conn).is_some());
        // The central encrypts with it at once: encryption_central has what comes after, §7.67.
        let e = bluetooth::wait_for(5_000, |e| matches!(e, Event::Encrypted { .. }));
        assert_eq!(e, Some(Event::Encrypted { conn, result: Ok(()) }));

        bluetooth::disconnect(conn, 0x13).unwrap();
        let e = bluetooth::wait_for(5_000, |e| matches!(e, Event::Disconnected { .. }));
        assert_eq!(e, Some(Event::Disconnected { conn, reason: 0x16 }));
    }
}

hermes::ktest_main!("pairing_central");
