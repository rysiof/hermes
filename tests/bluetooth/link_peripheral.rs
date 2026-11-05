//! A peripheral whose central goes without a word: the link layer's supervision timeout has to end the connection,
//! with reason 0x08, once nothing's been heard for the timeout, and not before.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicU32, Ordering};
use hermes::bluetooth::{self, Event, Service, gap};
use hermes::time::uptime_millis;

static NONE: [Service; 0] = [];

static CONNECTED_AT: AtomicU32 = AtomicU32::new(0);

hermes::ktest! {
    fn advertises_and_is_connected() {
        bluetooth::enable(&NONE).unwrap();
        let mut data = gap::AdData::new();
        gap::push(&mut data, gap::ad::FLAGS, &[gap::ad::GENERAL_DISCOVERABLE]);
        gap::push(&mut data, gap::ad::NAME_COMPLETE, b"link");
        bluetooth::advertise(50, true, data.as_slice(), &[]).unwrap();
        match bluetooth::wait_for(20_000, |e| matches!(e, Event::Connected { .. })) {
            Some(Event::Connected { params, .. }) => assert_eq!(params.timeout, 100),
            other => panic!("{:?}", other),
        }
        CONNECTED_AT.store(uptime_millis() as u32, Ordering::Relaxed);
    }

    fn the_central_going_is_a_supervision_timeout() {
        let e = bluetooth::wait_for(10_000, |e| matches!(e, Event::Disconnected { .. }));
        let took = uptime_millis() as u32 - CONNECTED_AT.load(Ordering::Relaxed);
        assert_eq!(e, Some(Event::Disconnected { reason: 0x08 }));
        // Its half second, then the 1 s timeout from the last packet heard, and an event or two either way.
        assert!((1_400..1_700).contains(&took), "{} ms", took);
        assert!(bluetooth::connection().is_none());
    }
}

hermes::ktest_main!("link_peripheral");
