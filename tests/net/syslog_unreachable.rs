//! The syslog backend with a server nobody answers for: each message is handed over without waiting, or dropped and
//! counted, so the log thread, and the console's backend behind it, go on as they would with no network at all. An
//! image of its own, as what's left waiting for a neighbour that never answers would otherwise be in the way of
//! another test's messages.
#![no_std]
#![no_main]

use hermes::log;

include!("common.rs");

hermes::log_module!(syslog_unreachable, Info);

hermes::ktest! {
    fn a_server_nobody_answers_for_costs_messages_not_time() {
        // Up, with an address, so that the network's there and the address is only unanswered.
        let _ = interface();
        // On slirp's subnet, but nobody: its address never resolves, so nothing to it ever leaves.
        log::net::set_server(core::net::SocketAddr::new(
            core::net::IpAddr::V4(core::net::Ipv4Addr::new(10, 0, 2, 99)),
            514,
        ));
        let (sent, lost) = (log::net::sent(), log::net::lost());
        let before = log::stats();
        let start = hermes::time::uptime_millis();
        // Each paced, so the queue never fills and none is dropped before the backends see it.
        for i in 0..40 {
            hermes::log_info!("to nobody {}", i);
            assert!(log::flush());
        }
        let took = hermes::time::uptime_millis() - start;
        // Waiting for the neighbour would have been seconds a message. Every message reached the console's
        // backend, after the net one, in the same pass.
        assert!(took < 2_000, "{took} ms for 40 messages");
        let after = log::stats();
        assert_eq!(after.dropped, before.dropped);
        assert!(after.written - before.written >= 40);
        // Each was either handed over or dropped, and counted.
        assert_eq!((log::net::sent() - sent) + (log::net::lost() - lost), 40);
    }
}

hermes::ktest_main!("syslog_unreachable");
