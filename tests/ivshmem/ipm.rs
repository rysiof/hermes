//! Zephyr's IPM on an ivshmem doorbell, `IPM_IVSHMEM`, between this machine and `tests/ivshmem:ipm_peer` in another
//! QEMU: each message to the other machine's ID comes back as a call of this one's callback.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicU32, Ordering};
use hermes::ipm::{IpmError, IpmRef};
use hermes::sync::Semaphore;
use hermes::time::Timeout;
use hermes_kcore::ivshmem::peers;

include!("shared.rs");

static CAME: Semaphore = Semaphore::new(0, 1000);
static COUNT: AtomicU32 = AtomicU32::new(0);

fn received(arg: usize, id: u32, data: &[u8]) {
    assert_eq!((arg, id, data.len()), (7, 0, 0));
    COUNT.fetch_add(1, Ordering::Relaxed);
    CAME.give();
}

fn ipm() -> IpmRef {
    let ipm = hermes::ipm::get("ipm_ivshmem0").expect("no IPM");
    ipm.register_callback(Some((received, 7)));
    ipm
}

/// The other machine's ID, once it's said it, having said this one's.
fn peer() -> u32 {
    let ivshmem = hermes::ivshmem::get("ivshmem0").expect("no ivshmem");
    let shared = || hermes_drivers::bus::Mmio(ivshmem.mem().0);
    peers::publish(&mut shared(), PEER_TABLE, 0, ivshmem.id());
    let deadline = hermes::time::uptime_millis() + 60_000;
    while hermes::time::uptime_millis() < deadline {
        if let Some(id) = peers::other(&mut shared(), PEER_TABLE, 0) {
            return id;
        }
        hermes::time::sleep(10);
    }
    panic!("the other machine never said its ID");
}

hermes::ktest! {
    fn it_carries_no_data_and_ids_up_to_a_peers() {
        let ipm = ipm();
        assert_eq!(ipm.max_data_size(), 0);
        assert_eq!(ipm.max_id(), 0xffff);
        assert_eq!(ipm.send(false, 1, b"data"), Err(IpmError::Invalid));
        assert_eq!(ipm.send(false, 0x1_0000, &[]), Err(IpmError::Invalid));
    }

    fn twenty_messages_each_answered() {
        let ipm = ipm();
        let other = peer();
        let before = COUNT.load(Ordering::Relaxed);
        for message in 1..=20 {
            ipm.send(false, other, &[]).unwrap();
            assert!(CAME.take(Timeout::from_millis(10_000)).is_ok(), "no answer to message {message}");
        }
        assert_eq!(COUNT.load(Ordering::Relaxed) - before, 20);
    }

    fn nothing_is_called_back_while_its_disabled() {
        let ipm = ipm();
        let other = peer();
        ipm.set_enabled(false).unwrap();
        let before = COUNT.load(Ordering::Relaxed);
        ipm.send(false, other, &[]).unwrap();
        hermes::time::sleep(500);
        assert_eq!(COUNT.load(Ordering::Relaxed), before);
        ipm.set_enabled(true).unwrap();
        ipm.send(false, other, &[]).unwrap();
        assert!(CAME.take(Timeout::from_millis(10_000)).is_ok());
    }
}

hermes::ktest_main!("ivshmem_ipm");
