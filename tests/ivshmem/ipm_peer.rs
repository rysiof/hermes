//! The other machine for `tests/ivshmem:ipm`: Zephyr's IPM on its doorbell, which answers each message with one
//! back to the test's machine, whose ID is in slot 0 of the table in the shared memory.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicU32, Ordering};
use hermes::println;
use hermes::sync::Semaphore;
use hermes::time::Timeout;
use hermes_kcore::ivshmem::peers;

include!("shared.rs");

static CAME: Semaphore = Semaphore::new(0, 1000);
static COUNT: AtomicU32 = AtomicU32::new(0);

fn received(_arg: usize, id: u32, data: &[u8]) {
    assert_eq!((id, data.len()), (0, 0), "IPM on ivshmem says ID 0 and carries nothing");
    COUNT.fetch_add(1, Ordering::Relaxed);
    CAME.give();
}

fn entry() {
    let ivshmem = hermes::ivshmem::get("ivshmem0").expect("no ivshmem");
    let ipm = hermes::ipm::get("ipm_ivshmem0").expect("no IPM");
    println!(
        "ID {}, data {} bytes, IDs up to {}",
        ivshmem.id(),
        ipm.max_data_size(),
        ipm.max_id()
    );
    ipm.register_callback(Some((received, 0)));
    peers::publish(
        &mut hermes_drivers::bus::Mmio(ivshmem.mem().0),
        PEER_TABLE,
        1,
        ivshmem.id(),
    );
    loop {
        if CAME.take(Timeout::from_millis(1000)).is_err() {
            continue;
        }
        let Some(test) = peers::other(&mut hermes_drivers::bus::Mmio(ivshmem.mem().0), PEER_TABLE, 1) else {
            continue;
        };
        ipm.send(false, test, &[]).unwrap();
        if COUNT.load(Ordering::Relaxed) == 20 {
            println!("answered 20 messages");
        }
    }
}

hermes::main!(entry);
