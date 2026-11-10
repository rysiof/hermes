//! Zephyr's IPC service with the RPMsg backend as the remote, against a host that isn't Hermes's:
//! `tools/ivshmem/rpmsg_host_peer.py`, written from the virtio and RPMsg specifications, a peer on the same ivshmem
//! server from the host, which sets the rings up and answers each message reversed.
#![no_std]
#![no_main]

extern crate alloc;

use alloc::format;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};
use hermes::ipc_service::Endpoint;
use hermes::sync::Locked;
use hermes::time::Timeout;

include!("inbox.rs");
inbox!(rev);

static ENDPOINT: Locked<Option<Endpoint>> = Locked::new(None);
static OPENED: AtomicBool = AtomicBool::new(false);

fn endpoint() -> Endpoint {
    if !OPENED.swap(true, Ordering::AcqRel) {
        // A remote's open waits for the host's DRIVER_OK.
        let instance = hermes::ipc_service::open_instance("ipc0").expect("no ipc0");
        let endpoint = instance.register_endpoint("rev", &rev::INBOX).unwrap();
        assert!(rev::BOUND.take(Timeout::from_millis(60_000)).is_ok(), "never bound");
        *ENDPOINT.lock(Timeout::Forever).unwrap() = Some(endpoint);
    }
    ENDPOINT.lock(Timeout::Forever).unwrap().expect("not bound")
}

hermes::ktest! {
    fn it_binds_to_the_hosts_endpoint_by_the_name_service() {
        assert_eq!(endpoint().tx_buffer_size(), 512 - 16);
    }

    fn forty_messages_come_back_reversed() {
        let endpoint = endpoint();
        for i in 0..40 {
            let message = format!("{i:02} to a host that isn't Hermes {}", "z".repeat(i * 10));
            endpoint.send(message.as_bytes()).unwrap();
            let mut reversed: Vec<u8> = message.into_bytes();
            reversed.reverse();
            assert_eq!(rev::next(10_000).expect("no answer"), reversed);
        }
    }

    fn ten_at_once() {
        let endpoint = endpoint();
        let messages: Vec<Vec<u8>> = (0..10).map(|i| format!("burst {i}").into_bytes()).collect();
        for message in &messages {
            endpoint.send(message).unwrap();
        }
        for message in &messages {
            let mut reversed = message.clone();
            reversed.reverse();
            assert_eq!(rev::next(10_000).expect("no answer"), reversed);
        }
    }
}

hermes::ktest_main!("ipc_service_rpmsg_python");
