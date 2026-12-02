//! A central that connects to `link_peripheral`, keeps the connection half a second, and ends: its machine stops,
//! and nothing more is sent, as if it had gone out of range. What's tested is the peripheral's side.
#![no_std]
#![no_main]

use hermes::bluetooth::{self, ConnParams, Event, Service, gap};

static NONE: [Service; 0] = [];
/// A supervision timeout of 1 s.
const PARAMS: ConnParams = ConnParams {
    interval: 24,
    latency: 0,
    timeout: 100,
};

hermes::ktest! {
    fn connects_stays_half_a_second_and_goes() {
        bluetooth::enable(&NONE).unwrap();
        bluetooth::scan(false, 30, 30, true).unwrap();
        let peer = loop {
            match bluetooth::next_event(10_000) {
                Some(Event::AdvReport { kind: 0x00, address, data, .. }) if gap::name(data.as_slice()) == Some(b"link") => {
                    break address
                }
                Some(_) => {}
                None => panic!("no peripheral"),
            }
        };
        bluetooth::stop_scan().unwrap();
        bluetooth::connect(peer, PARAMS).unwrap();
        let Some(Event::Connected { conn, .. }) = bluetooth::wait_for(10_000, |e| matches!(e, Event::Connected { .. })) else {
            panic!("not connected");
        };

        hermes::thread::sleep(500);
        assert!(bluetooth::connection(conn).is_some());
    }
}

hermes::ktest_main!("vanishing_central");
