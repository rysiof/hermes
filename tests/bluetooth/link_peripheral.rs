//! A peripheral whose central goes without a word: the link layer's supervision timeout has to end the connection,
//! with reason 0x08, once nothing's been heard for the timeout, and not before.
#![no_std]
#![no_main]

use hermes::bluetooth::{self, Event, Service, gap};
use hermes::time::uptime_millis;

static NONE: [Service; 0] = [];

hermes::ktest! {
    fn is_connected_and_times_out_when_the_central_goes() {
        bluetooth::enable(&NONE).unwrap();
        let mut data = gap::AdData::new();
        gap::push(&mut data, gap::ad::FLAGS, &[gap::ad::GENERAL_DISCOVERABLE]);
        gap::push(&mut data, gap::ad::NAME_COMPLETE, b"link");
        bluetooth::advertise(50, true, data.as_slice(), &[]).unwrap();
        let conn = match bluetooth::wait_for(20_000, |e| matches!(e, Event::Connected { .. })) {
            Some(Event::Connected { conn, params, .. }) => {
                assert_eq!(params.timeout, 100);
                conn
            }
            other => panic!("{:?}", other),
        };
        let connected_at = uptime_millis();

        let e = bluetooth::wait_for(10_000, |e| matches!(e, Event::Disconnected { .. }));
        let took = uptime_millis() - connected_at;
        assert_eq!(e, Some(Event::Disconnected { conn, reason: 0x08 }));
        // Its half second, then the 1 s timeout from the last packet heard, and an event or two either way.
        assert!((1_400..1_700).contains(&took), "{} ms", took);
        assert!(bluetooth::connection(conn).is_none());
    }
}

hermes::ktest_main!("link_peripheral");
