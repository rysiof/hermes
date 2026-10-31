//! Telemetry without a heap or a log: there's nothing about the heap, and the rest carries on.
#![no_std]
#![no_main]

use hermes::{ipc, stat_inc};
use hermes_kcore::telemetry::{END, parse_reply, read_request};

hermes::stats_group!(BARE, "bare", { events: counter });

hermes::ktest! {
    fn the_service_works_with_no_heap_and_no_log() {
        assert!(!cfg!(CONFIG_HEAP));
        assert!(!cfg!(CONFIG_LOG));
        stat_inc!(BARE::events);
        let mut buffer = [0; 512];
        let len = ipc::call("telemetry", &read_request(0), &mut buffer).unwrap();
        let reply = parse_reply(&buffer[..len]).unwrap();
        assert_eq!(reply.next, END);
        let mut found = false;
        for entry in reply.entries() {
            let entry = entry.unwrap();
            found |= entry.name == "bare.events" && entry.value == 1;
            assert!(!entry.name.starts_with("heap."));
        }
        assert!(found);
    }
}

hermes::ktest_main!("telemetry_noheap");
