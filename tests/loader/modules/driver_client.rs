//! A user-mode client of a service a driver offers. Exits with how many checks failed.
#![no_std]
#![no_main]

use hermes_user::Error;

fn main() {
    let mut failures = 0;
    let mut check = |ok: bool| {
        if !ok {
            failures += 1;
        }
    };
    let service = hermes_user::service_lookup("soft_irq_count").unwrap();
    let mut reply = [0u8; 4];
    check(hermes_user::ipc_call(service, b"", &mut reply) == Ok(4));
    check(u32::from_le_bytes(reply) >= 1);
    // The driver's function ran in the kernel, and its error came back through the same path.
    check(hermes_user::ipc_call(service, b"", &mut reply[..2]) == Err(Error::TooBig));
    // A pointer the kernel refuses never reaches the driver at all.
    // SAFETY: never actually read or written, as the kernel refuses it.
    let wild = unsafe { core::slice::from_raw_parts_mut((usize::MAX - 0xfff) as *mut u8, 4) };
    check(hermes_user::ipc_call(service, b"", wild) == Err(Error::BadAddress));
    // Only a domain can receive; this service has no thread to receive for it.
    check(hermes_user::ipc_receive(service, &mut reply).err() == Some(Error::BadHandle));
    hermes_user::exit(failures);
}

hermes_user::app!(name = "driver_client", stack = 8192, priority = 12, main);
