//! A central holding two heart-rate sensors at once, `BT_MAX_CONN` two: it finds Zephyr's peripheral_hr on one
//! machine, connects and subscribes, then finds the other's, on another, and does the same, and is notified by both,
//! each on its own connection, its link layer keeping the two connections' events apart, the second's anchors put
//! between the first's. See docs/DESIGN.md §7.67. One case, as the steps have to be in order.
#![no_std]
#![no_main]

use hermes::bluetooth::{self, Address, Conn, ConnParams, Event, Service, Uuid, client, gap};

static NONE: [Service; 0] = [];
const PARAMS: ConnParams = ConnParams {
    interval: 24,
    latency: 0,
    timeout: 400,
};

/// Scans for a heart-rate sensor that isn't `but`, and connects to it.
fn connect_to_another(but: Option<Address>) -> (Conn, Address) {
    bluetooth::scan(true, 60, 30, false).unwrap();
    let peer = loop {
        match bluetooth::next_event(10_000) {
            Some(Event::AdvReport {
                kind: 0x00,
                address,
                data,
                ..
            }) if gap::has_uuid16(data.as_slice(), 0x180d) && Some(address) != but => {
                break address;
            }
            Some(_) => {}
            None => panic!("no other sensor"),
        }
    };
    bluetooth::stop_scan().unwrap();
    bluetooth::connect(peer, PARAMS).unwrap();
    let Some(Event::Connected { conn, .. }) = bluetooth::wait_for(10_000, |e| matches!(e, Event::Connected { .. }))
    else {
        panic!("not connected to {}", peer);
    };
    (conn, peer)
}

/// The heart rate's CCCD, subscribed to.
fn subscribe(conn: Conn) {
    let (start, end) = client::discover_service(conn, Uuid::U16(0x180d)).unwrap();
    let chars = client::discover_characteristics(conn, start, end).unwrap();
    let (measurement, _) = bluetooth::find_characteristic(chars.iter(), Uuid::U16(0x2a37)).unwrap();
    let descriptors = client::discover_descriptors(conn, measurement + 1, end).unwrap();
    let cccd = bluetooth::cccd_of(descriptors.iter(), measurement).unwrap();
    client::subscribe(conn, cccd, true, false).unwrap();
}

hermes::ktest! {
    fn holds_two_sensors_and_is_notified_by_each() {
        bluetooth::enable(&NONE).unwrap();
        let (first, a) = connect_to_another(None);
        subscribe(first);
        let (second, b) = connect_to_another(Some(a));
        assert_ne!((first, a), (second, b));
        assert_eq!(bluetooth::connections(), 2);
        subscribe(second);

        // Each notifies once a second: three of each.
        let mut heard = [0u32; 2];
        while heard[0] < 3 || heard[1] < 3 {
            match bluetooth::next_event(5_000) {
                Some(Event::Notification { conn, .. }) => heard[usize::from(conn != first)] += 1,
                Some(Event::Disconnected { conn, reason }) => panic!("{} lost: {:#x}", conn, reason),
                Some(_) => {}
                None => panic!("notified {:?} times", heard),
            }
        }
        assert_eq!(bluetooth::connections(), 2);
        for conn in [first, second] {
            bluetooth::disconnect(conn, 0x13).unwrap();
            let e = bluetooth::wait_for(5_000, |e| matches!(e, Event::Disconnected { .. }));
            assert_eq!(e, Some(Event::Disconnected { conn, reason: 0x16 }));
        }
        let s = bluetooth::radio_stats();
        hermes::println!("radio: {} sent, {} heard, {} late", s.transmitted, s.received, s.late);
    }
}

hermes::ktest_main!("multi_central");
