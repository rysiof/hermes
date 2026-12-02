//! A peripheral and a central at once, `BT_MAX_CONN` two: this node finds `multi_sensor`, connects to it and
//! subscribes; then advertises the Heart Rate service, and Zephyr's central_hr connects to it and subscribes. It
//! notifies Zephyr's central while it's notified by its own peripheral: its link layer keeps its own master's events
//! clear of Zephyr's master's, whose anchors it doesn't choose. See docs/DESIGN.md §7.67.
#![no_std]
#![no_main]

use hermes::bluetooth::{
    self, Characteristic, Conn, ConnParams, Event, NOTIFY, Role, Service, Uuid, client, gap, server,
};

static HEART_RATE: [Characteristic; 1] = [Characteristic {
    uuid: Uuid::U16(0x2a37),
    properties: NOTIFY,
    initial: &[0, 70],
    max_len: 0,
}];
static SERVICES: [Service; 1] = [Service {
    uuid: Uuid::U16(0x180d),
    characteristics: &HEART_RATE,
}];
/// `multi_sensor`'s: Environmental Sensing's temperature, which Zephyr's central_hr doesn't look for.
const ESS: Uuid = Uuid::U16(0x181a);
const TEMPERATURE: Uuid = Uuid::U16(0x2a6e);
const PARAMS: ConnParams = ConnParams {
    interval: 24,
    latency: 0,
    timeout: 400,
};

fn connect_to_sensor() -> Conn {
    bluetooth::scan(true, 60, 30, true).unwrap();
    let peer = loop {
        match bluetooth::next_event(10_000) {
            Some(Event::AdvReport {
                kind: 0x00,
                address,
                data,
                ..
            }) if gap::has_uuid16(data.as_slice(), 0x181a) => {
                break address;
            }
            Some(_) => {}
            None => panic!("no sensor"),
        }
    };
    bluetooth::stop_scan().unwrap();
    bluetooth::connect(peer, PARAMS).unwrap();
    let Some(Event::Connected {
        conn,
        role: Role::Master,
        ..
    }) = bluetooth::wait_for(10_000, |e| matches!(e, Event::Connected { .. }))
    else {
        panic!("not connected");
    };
    let (start, end) = client::discover_service(conn, ESS).unwrap();
    let chars = client::discover_characteristics(conn, start, end).unwrap();
    let (value, _) = bluetooth::find_characteristic(chars.iter(), TEMPERATURE).unwrap();
    let descriptors = client::discover_descriptors(conn, value + 1, end).unwrap();
    let cccd = bluetooth::cccd_of(descriptors.iter(), value).unwrap();
    client::subscribe(conn, cccd, true, false).unwrap();
    conn
}

hermes::ktest! {
    fn is_a_peripheral_and_a_central_at_once() {
        bluetooth::enable(&SERVICES).unwrap();
        let as_central = connect_to_sensor();

        let mut data = gap::AdData::new();
        gap::push(&mut data, gap::ad::FLAGS, &[gap::ad::GENERAL_DISCOVERABLE]);
        gap::push(&mut data, gap::ad::UUID16_ALL, &[0x0d, 0x18]);
        bluetooth::advertise(50, true, data.as_slice(), &[]).unwrap();
        let as_peripheral = loop {
            match bluetooth::next_event(20_000) {
                Some(Event::Connected { conn, role: Role::Slave, .. }) => break conn,
                Some(Event::Disconnected { conn, reason }) => panic!("{} lost: {:#x}", conn, reason),
                Some(_) => {}
                None => panic!("no central came"),
            }
        };
        assert_eq!(bluetooth::connections(), 2);

        // A beat every 300 ms to Zephyr's central, once it's subscribed, and its own sensor's notifications meanwhile.
        let measurement = server::handle_of(Uuid::U16(0x180d), Uuid::U16(0x2a37)).unwrap();
        let (mut sent, mut heard) = (0u8, 0u32);
        let deadline = hermes::time::uptime_millis() + 15_000;
        while sent < 5 || heard < 5 {
            assert!(hermes::time::uptime_millis() < deadline, "sent {} and heard {}", sent, heard);
            let until = hermes::time::uptime_millis() + 300;
            while let Some(e) = bluetooth::next_event(until.saturating_sub(hermes::time::uptime_millis())) {
                match e {
                    Event::Notification { conn, .. } if conn == as_central => heard += 1,
                    Event::Disconnected { conn, reason } => panic!("{} lost: {:#x}", conn, reason),
                    _ => {}
                }
            }
            if server::notify(measurement, &[0, 100 + sent]) == Ok(true) {
                sent += 1;
            }
        }
        for conn in [as_central, as_peripheral] {
            bluetooth::disconnect(conn, 0x13).unwrap();
            let e = bluetooth::wait_for(5_000, |e| matches!(e, Event::Disconnected { .. }));
            assert_eq!(e, Some(Event::Disconnected { conn, reason: 0x16 }));
        }
    }
}

hermes::ktest_main!("multi_role");
