//! The other machine for `tests/ivshmem:doorbell`: on the same ivshmem server, it says its ID in slot 1 of the
//! table, and answers each ring of its vector 1 by counting it and ringing the test's machine on vector 0.
#![no_std]
#![no_main]

use hermes::poll::{PollEvent, PollSignal};
use hermes::time::Timeout;
use hermes::println;
use hermes_kcore::ivshmem::peers;

include!("shared.rs");

static RUNG: PollSignal = PollSignal::new();

fn entry() {
    let ivshmem = hermes::ivshmem::get("ivshmem0").expect("no ivshmem");
    let id = ivshmem.id();
    println!("ID {id}, {} vectors", ivshmem.vectors());
    hermes::ivshmem::register_handler(ivshmem, &RUNG, 1).unwrap();
    peers::publish(&mut hermes_drivers::bus::Mmio(ivshmem.mem().0), PEER_TABLE, 1, id);
    let mut answered = 0u32;
    loop {
        let mut events = [PollEvent::signal(&RUNG)];
        if hermes::poll::poll(&mut events, Timeout::from_millis(1000)).unwrap_or(0) == 0 {
            continue;
        }
        RUNG.reset();
        let Some(test) = peers::other(&mut hermes_drivers::bus::Mmio(ivshmem.mem().0), PEER_TABLE, 1) else {
            println!("rung before the test said who it is");
            continue;
        };
        // Every ring is answered once, however many came together.
        let pings = ivshmem.read32(PINGS).unwrap();
        while answered < pings {
            answered += 1;
            ivshmem.write32(PONGS, answered);
            ivshmem.int_peer(test, 0).unwrap();
        }
        if answered == 100 {
            println!("answered 100 rings");
        }
    }
}

hermes::main!(entry);
