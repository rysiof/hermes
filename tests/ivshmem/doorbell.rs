//! Two machines on one ivshmem server, by QEMU's `ivshmem-doorbell`: this one and `tests/ivshmem:doorbell_peer` in
//! another QEMU find each other's IDs in the shared memory and ring each other, a hundred times each way.
#![no_std]
#![no_main]

use hermes::ivshmem::{Ivshmem, IvshmemError};
use hermes::poll::{PollEvent, PollSignal};
use hermes::time::Timeout;
use hermes_kcore::ivshmem::peers;

include!("shared.rs");

static RUNG: PollSignal = PollSignal::new();

fn ivshmem() -> &'static Ivshmem {
    hermes::ivshmem::get("ivshmem0").expect("no ivshmem")
}

/// The other machine's ID, once it's said it.
fn peer(ivshmem: &Ivshmem) -> u32 {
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

/// Waits for vector 0 to ring.
fn rung(millis: u64) -> bool {
    let mut events = [PollEvent::signal(&RUNG)];
    let ready = hermes::poll::poll(&mut events, Timeout::from_millis(millis)).unwrap_or(0) > 0;
    RUNG.reset();
    ready
}

hermes::ktest! {
    fn it_is_a_doorbell_with_two_vectors_and_an_id_from_the_server() {
        let ivshmem = ivshmem();
        assert_eq!(ivshmem.mem().1, 1 << 20);
        assert_eq!(ivshmem.vectors(), 2);
        // Two machines connected, so it's 0 or 1, and the other machine has the other.
        assert!(ivshmem.id() <= 1, "{}", ivshmem.id());
        assert_eq!(ivshmem.int_peer(0, 2), Err(IvshmemError::NoSuchVector));
        assert_eq!(ivshmem.int_peer(0x1_0000, 0), Err(IvshmemError::NoSuchPeer));
        hermes::ivshmem::register_handler(ivshmem, &RUNG, 0).unwrap();
    }

    fn each_finds_the_others_id_in_the_shared_memory() {
        let ivshmem = ivshmem();
        hermes::ivshmem::register_handler(ivshmem, &RUNG, 0).unwrap();
        let other = peer(ivshmem);
        assert_ne!(other, ivshmem.id());
        assert!(other <= 1, "{other}");
    }

    fn a_hundred_rings_each_way() {
        let ivshmem = ivshmem();
        hermes::ivshmem::register_handler(ivshmem, &RUNG, 0).unwrap();
        let other = peer(ivshmem);
        let before = ivshmem.rings();
        for ping in 1..=100u32 {
            ivshmem.write32(PINGS, ping);
            ivshmem.int_peer(other, 1).unwrap();
            // An answer is a ring back, with the count where it was asked for.
            let deadline = hermes::time::uptime_millis() + 10_000;
            while ivshmem.read32(PONGS) != Some(ping) {
                assert!(hermes::time::uptime_millis() < deadline, "no answer to ring {ping}");
                rung(100);
            }
        }
        // Every answer rang here: some may have come together, but none's lost for long.
        let deadline = hermes::time::uptime_millis() + 2_000;
        while ivshmem.rings() - before < 100 && hermes::time::uptime_millis() < deadline {
            rung(10);
        }
        let rings = ivshmem.rings() - before;
        hermes::println!("{rings} of 100 rings came back");
        assert!((90..=100).contains(&rings), "{rings} rings of 100 came back");
    }

    fn ringing_a_peer_that_isnt_there_does_nothing() {
        let ivshmem = ivshmem();
        let before = ivshmem.read32(PONGS);
        ivshmem.int_peer(7, 1).unwrap();
        hermes::time::sleep(200);
        assert_eq!(ivshmem.read32(PONGS), before);
    }
}

hermes::ktest_main!("ivshmem_doorbell");
