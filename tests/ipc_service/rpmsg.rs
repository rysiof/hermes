//! Zephyr's IPC service with the RPMsg backend between two machines on one ivshmem: this one is the host, with the
//! virtio rings in the shared memory, and `tests/ipc_service:rpmsg_remote` in another QEMU the remote, whose two
//! endpoints the name service announces. Each answers differently, so a message on the wrong one would show.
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
inbox!(upper);
inbox!(count);

static ENDPOINTS: Locked<Option<(Endpoint, Endpoint)>> = Locked::new(None);
static OPENED: AtomicBool = AtomicBool::new(false);

fn endpoints() -> (Endpoint, Endpoint) {
    if !OPENED.swap(true, Ordering::AcqRel) {
        let instance = hermes::ipc_service::open_instance("ipc0").expect("no ipc0");
        let upper = instance.register_endpoint("upper", &upper::INBOX).unwrap();
        let count = instance.register_endpoint("count", &count::INBOX).unwrap();
        assert_eq!(
            instance.register_endpoint("third", &count::INBOX).err(),
            Some(IpcError::NoEndpoint),
            "two endpoints an instance"
        );
        assert!(
            upper::BOUND.take(Timeout::from_millis(60_000)).is_ok(),
            "upper never bound"
        );
        assert!(
            count::BOUND.take(Timeout::from_millis(60_000)).is_ok(),
            "count never bound"
        );
        *ENDPOINTS.lock(Timeout::Forever).unwrap() = Some((upper, count));
    }
    ENDPOINTS.lock(Timeout::Forever).unwrap().expect("not bound")
}

hermes::ktest! {
    fn both_endpoints_bind_by_the_name_service() {
        let (upper, count) = endpoints();
        assert_eq!(upper.tx_buffer_size(), 512 - 16);
        assert_eq!(count.tx_buffer_size(), 512 - 16);
    }

    fn each_endpoint_gets_its_own_answers() {
        let (upper, count) = endpoints();
        for i in 0..50 {
            let message = format!("message {i} to upper");
            upper.send(message.as_bytes()).unwrap();
            count.send(&[b'x'; 77][..i + 1]).unwrap();
            assert_eq!(upper::next(10_000).expect("no answer on upper"), message.to_ascii_uppercase().into_bytes());
            assert_eq!(count::next(10_000).expect("no answer on count"), format!("{} bytes", i + 1).into_bytes());
        }
    }

    fn more_than_the_rings_hold_at_once() {
        let (upper, _) = endpoints();
        // 32 buffers each way: the sender takes back what the remote's used as it goes.
        let messages: Vec<Vec<u8>> = (0..100).map(|i| format!("{i:03} {}", "y".repeat(400)).into_bytes()).collect();
        for message in &messages {
            upper.send(message).unwrap();
        }
        for message in &messages {
            assert_eq!(upper::next(10_000).expect("no answer"), message.to_ascii_uppercase());
        }
    }

    fn a_message_longer_than_a_buffer_is_refused() {
        let (upper, _) = endpoints();
        assert_eq!(upper.send(&[0; 497]), Err(IpcError::TooLong));
        assert_eq!(upper.send(&[0; 496]), Ok(496));
        assert_eq!(upper::next(10_000).expect("no answer").len(), 496);
    }
}

hermes::ktest_main!("ipc_service_rpmsg");
