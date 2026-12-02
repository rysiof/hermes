//! A heart-rate sensor that asks its central to secure the link, by Security Request: Zephyr's central_hr pairs by
//! LE Secure Connections, encrypts with the key, which this link layer does in software and Zephyr's controller on
//! Renode's model of the nRF52840's CCM, and is given this sensor's identity, bonding. The central's notified,
//! encrypted. Then the connection's ended, the central comes back, and asked again it encrypts with the bond, with
//! no pairing. What goes on air is decrypted by the air check with the key printed here. See docs/DESIGN.md §7.67.
//! One case, as the steps have to be in order.
#![no_std]
#![no_main]

use hermes::bluetooth::{self, Characteristic, Event, NOTIFY, Service, Uuid, gap, server};
use hermes::println;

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

fn advertise() {
    let mut data = gap::AdData::new();
    gap::push(&mut data, gap::ad::FLAGS, &[gap::ad::GENERAL_DISCOVERABLE]);
    gap::push(&mut data, gap::ad::UUID16_ALL, &[0x0d, 0x18]);
    bluetooth::advertise(50, true, data.as_slice(), &[]).unwrap();
}

/// Notifies `beats` heart rates, encrypted, once the central's subscribed, which it may have been already.
fn beat(conn: bluetooth::Conn, beats: u8) {
    let measurement = server::handle_of(Uuid::U16(0x180d), Uuid::U16(0x2a37)).unwrap();
    let mut sent = 0;
    for _ in 0..100 {
        hermes::time::sleep(200);
        assert!(bluetooth::is_encrypted(conn));
        if server::notify(measurement, &[0, 80 + sent]) == Ok(true) {
            sent += 1;
            if sent == beats {
                break;
            }
        }
    }
    assert_eq!(sent, beats, "never subscribed");
    hermes::time::sleep(300);
}

/// The key, for the air check to decrypt what went on air with.
fn print_ltk(ltk: &[u8; 16]) {
    let mut hex = [0u8; 32];
    for (i, b) in ltk.iter().enumerate() {
        hex[2 * i] = b"0123456789abcdef"[usize::from(b >> 4)];
        hex[2 * i + 1] = b"0123456789abcdef"[usize::from(b & 15)];
    }
    println!("air-check ltk: {}", core::str::from_utf8(&hex).unwrap());
}

fn disconnect(conn: bluetooth::Conn) {
    bluetooth::disconnect(conn, 0x13).unwrap();
    let e = bluetooth::wait_for(5_000, |e| matches!(e, Event::Disconnected { .. }));
    assert!(matches!(e, Some(Event::Disconnected { .. })), "{:?}", e);
}

hermes::ktest! {
    fn pairs_bonds_and_encrypts_again_from_the_bond() {
        bluetooth::enable(&SERVICES).unwrap();
        advertise();
        let Some(Event::Connected { conn, peer, .. }) = bluetooth::wait_for(20_000, |e| matches!(e, Event::Connected { .. })) else {
            panic!("no central");
        };

        bluetooth::pair(conn).unwrap();
        assert_eq!(bluetooth::wait_for(20_000, |e| matches!(e, Event::Paired { .. })), Some(Event::Paired { conn, result: Ok(()) }));
        let ltk = bluetooth::ltk(conn).unwrap();
        print_ltk(&ltk);
        assert_eq!(bluetooth::wait_for(5_000, |e| matches!(e, Event::Encrypted { .. })), Some(Event::Encrypted { conn, result: Ok(()) }));
        // Zephyr, with no privacy, gives no identity of its own and takes this one's.
        let Some(Event::Bonded { bond, .. }) = bluetooth::wait_for(5_000, |e| matches!(e, Event::Bonded { .. })) else {
            panic!("not bonded");
        };
        assert_eq!((bond.peer, bond.ltk, bond.peer_irk), (peer, ltk, None));
        beat(conn, 3);
        disconnect(conn);

        // The central's back, and encrypts with the bond: an Encrypted with no Paired before it.
        advertise();
        let Some(Event::Connected { conn, .. }) = bluetooth::wait_for(20_000, |e| matches!(e, Event::Connected { .. })) else {
            panic!("the central never came back");
        };
        bluetooth::pair(conn).unwrap();
        let e = bluetooth::wait_for(10_000, |e| matches!(e, Event::Paired { .. } | Event::Encrypted { .. }));
        assert_eq!(e, Some(Event::Encrypted { conn, result: Ok(()) }));
        assert_eq!(bluetooth::ltk(conn), None, "no pairing this time");
        beat(conn, 3);
        disconnect(conn);
    }
}

hermes::ktest_main!("encryption_peripheral");
