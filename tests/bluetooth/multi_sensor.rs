//! `multi_role`'s own peripheral: a temperature sensor, Environmental Sensing rather than Heart Rate so that Zephyr's
//! central_hr leaves it be, which notifies its central every 200 ms until it's disconnected. See docs/DESIGN.md §7.67.
#![no_std]
#![no_main]

use hermes::bluetooth::{self, Characteristic, Event, NOTIFY, Service, Uuid, gap, server};

static TEMPERATURE: [Characteristic; 1] = [Characteristic {
    uuid: Uuid::U16(0x2a6e),
    properties: NOTIFY,
    initial: &[0, 0],
    max_len: 0,
}];
static SERVICES: [Service; 1] = [Service {
    uuid: Uuid::U16(0x181a),
    characteristics: &TEMPERATURE,
}];

hermes::ktest! {
    fn notifies_until_disconnected() {
        bluetooth::enable(&SERVICES).unwrap();
        let mut data = gap::AdData::new();
        gap::push(&mut data, gap::ad::FLAGS, &[gap::ad::GENERAL_DISCOVERABLE]);
        gap::push(&mut data, gap::ad::UUID16_ALL, &[0x1a, 0x18]);
        bluetooth::advertise(50, true, data.as_slice(), &[]).unwrap();
        assert!(bluetooth::wait_for(20_000, |e| matches!(e, Event::Connected { .. })).is_some());
        let value = server::handle_of(Uuid::U16(0x181a), Uuid::U16(0x2a6e)).unwrap();
        let mut sent = 0u32;
        loop {
            if let Some(Event::Disconnected { reason, .. }) =
                bluetooth::wait_for(200, |e| matches!(e, Event::Disconnected { .. }))
            {
                assert_eq!(reason, 0x13);
                break;
            }
            if server::notify(value, &(2_000 + sent as u16).to_le_bytes()) == Ok(true) {
                sent += 1;
            }
        }
        assert!(sent >= 5, "notified {} times", sent);
    }
}

hermes::ktest_main!("multi_sensor");
