//! A broadcaster and nothing else, BT_BROADCASTER without BT_PERIPHERAL: ADV_NONCONN_IND every 100 ms for three
//! seconds, for `observer` and Zephyr's central_hr to hear. Connectable advertising isn't built.
#![no_std]
#![no_main]

use hermes::bluetooth::{self, Error, Service, gap};

static NONE: [Service; 0] = [];

hermes::ktest! {
    fn connectable_advertising_isnt_built() {
        bluetooth::enable(&NONE).unwrap();
        assert_eq!(bluetooth::advertise(100, true, &[], &[]), Err(Error::NotSupported));
    }

    fn broadcasts_for_three_seconds() {
        let mut data = gap::AdData::new();
        gap::push(&mut data, gap::ad::FLAGS, &[0x04]);
        gap::push(&mut data, gap::ad::NAME_COMPLETE, b"beacon");
        // A manufacturer's data, the SIG's company ID for none, and a count.
        gap::push(&mut data, 0xff, &[0xff, 0xff, 1, 2, 3]);
        bluetooth::advertise(100, false, data.as_slice(), &[]).unwrap();
        hermes::thread::sleep(3_000);
        bluetooth::stop_advertising().unwrap();
        let s = bluetooth::radio_stats();
        // Three channels an event, ten events a second, less advDelay's up to 10 ms each.
        assert!((75..=93).contains(&s.transmitted), "{} sent", s.transmitted);
        assert_eq!(s.received, 0, "a broadcaster never listens");
    }
}

hermes::ktest_main!("beacon");
