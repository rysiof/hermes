//! An observer and nothing else, BT_OBSERVER: a passive scan, which hears `beacon` and never asks it anything.
//! Connecting isn't built.
#![no_std]
#![no_main]

use hermes::bluetooth::{self, Event, Service, gap};

static NONE: [Service; 0] = [];

hermes::ktest! {
    fn hears_the_beacon_passively() {
        bluetooth::enable(&NONE).unwrap();
        bluetooth::scan(false, 50, 50, false).unwrap();
        let mut heard = 0;
        let deadline = hermes::time::uptime_millis() + 2_000;
        while let Some(e) = bluetooth::next_event(deadline.saturating_sub(hermes::time::uptime_millis())) {
            if let Event::AdvReport { kind, address, data, .. } = e
                && gap::name(data.as_slice()) == Some(b"beacon")
            {
                assert_eq!(kind, 0x03, "ADV_NONCONN_IND");
                assert!(address.random);
                let manufacturer = gap::structures(data.as_slice()).find(|&(t, _)| t == 0xff).map(|(_, v)| v);
                assert_eq!(manufacturer, Some(&[0xff, 0xff, 1, 2, 3][..]));
                heard += 1;
            }
        }
        bluetooth::stop_scan().unwrap();
        // Without filtering duplicates, one report for each event's packet on the channel it's on, 50 ms at a time.
        assert!(heard >= 10, "heard {}", heard);
        assert_eq!(bluetooth::radio_stats().transmitted, 0, "a passive scan sends nothing");
    }
}

hermes::ktest_main!("observer");
