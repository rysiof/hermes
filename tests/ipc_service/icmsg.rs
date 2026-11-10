//! Zephyr's IPC service with the ICMsg backend between two machines on one ivshmem: this one and
//! `tests/ipc_service:icmsg_remote` in another QEMU, which answers in capitals. The packet buffers are in the shared
//! memory, and each machine signals the other on the doorbell's vector 1, through the mailbox on it.
#![no_std]
#![no_main]

extern crate alloc;

use alloc::format;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};
use hermes::ipc_service::{Endpoint, IpcError};
use hermes::sync::Locked;
use hermes::time::Timeout;

include!("inbox.rs");
inbox!(test);

static ENDPOINT: Locked<Option<Endpoint>> = Locked::new(None);
static OPENED: AtomicBool = AtomicBool::new(false);

/// The endpoint, bound: opened and registered by whichever case comes first.
fn endpoint() -> Endpoint {
    if !OPENED.swap(true, Ordering::AcqRel) {
        let instance = hermes::ipc_service::open_instance("ipc0").expect("no ipc0");
        assert_eq!(
            hermes::ipc_service::open_instance("ipc0").err(),
            Some(IpcError::AlreadyOpen)
        );
        let endpoint = instance.register_endpoint("test", &test::INBOX).unwrap();
        assert_eq!(
            instance.register_endpoint("second", &test::INBOX).err(),
            Some(IpcError::AlreadyOpen),
            "one endpoint"
        );
        assert!(test::BOUND.take(Timeout::from_millis(60_000)).is_ok(), "never bound");
        *ENDPOINT.lock(Timeout::Forever).unwrap() = Some(endpoint);
    }
    ENDPOINT.lock(Timeout::Forever).unwrap().expect("not bound")
}

hermes::ktest! {
    fn it_binds_to_the_other_machine() {
        endpoint();
        assert!(test::BOUND.take(Timeout::from_millis(200)).is_err(), "bound once");
    }

    fn a_hundred_messages_each_answered() {
        let endpoint = endpoint();
        for i in 0..100 {
            let message = format!("ping {i} from the test");
            assert_eq!(endpoint.send(message.as_bytes()), Ok(message.len()));
            let answer = test::next(10_000).expect("no answer");
            assert_eq!(answer, message.to_ascii_uppercase().into_bytes());
        }
    }

    fn many_sent_at_once_are_all_answered_in_order() {
        let endpoint = endpoint();
        // More than the 4 KiB buffer holds at once, so the sender waits for the other end to read.
        let messages: Vec<Vec<u8>> = (0..60).map(|i| format!("{i:03} {}", "x".repeat(90)).into_bytes()).collect();
        for message in &messages {
            endpoint.send(message).unwrap();
        }
        for message in &messages {
            assert_eq!(test::next(10_000).expect("no answer"), message.to_ascii_uppercase());
        }
    }

    fn a_long_message_and_an_empty_one() {
        let endpoint = endpoint();
        let long: Vec<u8> = (0..1000).map(|i| b'a' + (i % 26) as u8).collect();
        endpoint.send(&long).unwrap();
        assert_eq!(test::next(10_000).expect("no answer"), long.to_ascii_uppercase());
        assert_eq!(endpoint.send(b""), Err(IpcError::NoData));
        assert!(endpoint.tx_buffer_size() >= 1000);
    }
}

hermes::ktest_main!("ipc_service_icmsg");
