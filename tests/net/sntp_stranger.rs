//! `hermes::net::sntp` against chronyd: `tools/net_peer/sntp_stranger.py`, on a tap device in a namespace of the run's
//! own.
#![no_std]
#![no_main]

extern crate alloc;

use hermes::net::sntp::{self, QueryError};

include!("stranger_common.rs");

hermes::ktest! {
    fn the_time_is_between_when_it_was_asked_for_and_when_it_was_told() {
        start();
        for server in [PEER, PEER6] {
            tell(format_args!("asking"));
            let time = sntp::query(SocketAddr::new(server, 123), LONG).unwrap();
            // The peer refuses one that's a millisecond out.
            tell(format_args!("time {} {}", time.seconds, time.fraction));
        }
        ended(2);
    }

    fn a_server_that_is_not_synchronized_is_not_believed() {
        start();
        for server in [PEER, PEER6] {
            assert_eq!(sntp::query(SocketAddr::new(server, 1123), LONG), Err(QueryError::NotSynchronised));
        }
        ended(2);
    }
}

hermes::ktest_main!("net_sntp_stranger");
