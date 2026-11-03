//! What the console's input does to a stream of bytes that isn't text: every value, from the host, by
//! `feed` in `hermes_test`. The receivers' tests count on this, so it's checked on its own first.
#![no_std]
#![no_main]

use hermes::console::input;
use hermes::time::Timeout;

hermes::ktest! {
    fn every_byte_value_comes_through_as_it_was_sent() {
        hermes::println!("HERMES-FEED");
        let mut expected = [0u8; 768];
        for (at, byte) in expected.iter_mut().enumerate() {
            *byte = if at < 512 { at as u8 } else { 255 - (at - 512) as u8 };
        }
        for (at, want) in expected.iter().enumerate() {
            let got = input::read(Timeout::from_millis(20_000)).unwrap_or_else(|_| panic!("nothing after {at} bytes"));
            assert_eq!(got, *want, "byte {at}");
        }
        assert_eq!(input::try_read(), None);
        let stats = input::stats();
        assert_eq!(stats.dropped, 0);
        assert!(stats.interrupts > 0);
    }
}

hermes::ktest_main!("feed");
