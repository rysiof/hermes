//! A heart-rate sensor that asks its central to pair, by Security Request, and is paired by LE Secure Connections
//! and Just Works: by Zephyr's central_hr, or `pairing_central`, which may have started already. One case, as the
//! steps have to be in order and cases needn't be.
#![no_std]
#![no_main]

use hermes::bluetooth::{self, Characteristic, Event, NOTIFY, Service, Uuid, gap};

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

hermes::ktest! {
    fn asks_to_be_paired_and_is() {
        bluetooth::enable(&SERVICES).unwrap();
        let mut data = gap::AdData::new();
        gap::push(&mut data, gap::ad::FLAGS, &[gap::ad::GENERAL_DISCOVERABLE]);
        gap::push(&mut data, gap::ad::UUID16_ALL, &[0x0d, 0x18]);
        bluetooth::advertise(50, true, data.as_slice(), &[]).unwrap();
        let Some(Event::Connected { conn, .. }) = bluetooth::wait_for(20_000, |e| matches!(e, Event::Connected { .. })) else {
            panic!("not connected");
        };

        bluetooth::pair(conn).unwrap();
        let e = bluetooth::wait_for(20_000, |e| matches!(e, Event::Paired { .. }));
        assert_eq!(e, Some(Event::Paired { conn, result: Ok(()) }));
        assert!(bluetooth::ltk(conn).is_some());

        // Zephyr's central goes on to encrypt with the key: encryption_peripheral has what comes after, §7.67.
        let e = bluetooth::wait_for(5_000, |e| matches!(e, Event::Encrypted { .. }));
        assert_eq!(e, Some(Event::Encrypted { conn, result: Ok(()) }));
        if bluetooth::wait_for(2_000, |e| matches!(e, Event::Disconnected { .. })).is_none() {
            bluetooth::disconnect(conn, 0x13).unwrap();
            let e = bluetooth::wait_for(5_000, |e| matches!(e, Event::Disconnected { .. }));
            assert!(matches!(e, Some(Event::Disconnected { .. })), "{:?}", e);
        }
    }
}

hermes::ktest_main!("pairing_peripheral");
