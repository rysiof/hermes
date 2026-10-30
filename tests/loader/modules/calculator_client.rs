//! A client in another domain. Exits with how many checks failed.
#![no_std]
#![no_main]

use hermes_user::Error;

fn lookup() -> usize {
    loop {
        match hermes_user::service_lookup("calculator") {
            Ok(service) => return service,
            Err(_) => hermes_user::sleep(1),
        }
    }
}

fn main() {
    let mut failures = 0;
    let mut check = |ok: bool| {
        if !ok {
            failures += 1;
        }
    };
    let service = lookup();
    let mut reply = [0u8; 16];
    for (a, b) in [(2u32, 3u32), (100, 200), (7, 6)] {
        let mut request = [0u8; 8];
        request[0..4].copy_from_slice(&a.to_le_bytes());
        request[4..8].copy_from_slice(&b.to_le_bytes());
        check(hermes_user::ipc_call(service, &request, &mut reply) == Ok(8));
        check(u32::from_le_bytes(reply[0..4].try_into().unwrap()) == a + b);
        check(u32::from_le_bytes(reply[4..8].try_into().unwrap()) == a * b);
    }
    check(hermes_user::ipc_call(service, b"xx", &mut reply) == Ok(3));
    check(&reply[..3] == b"bad");
    // A reply that won't fit is an error here and there, rather than a truncated answer.
    check(hermes_user::ipc_call(service, b"xx", &mut reply[..1]) == Err(Error::TooBig));
    // Nothing the kernel can't check gets through.
    check(hermes_user::ipc_call(service + 100, b"xx", &mut reply) == Err(Error::BadHandle));
    check(hermes_user::service_lookup("no such thing") == Err(Error::NotFound));
    check(hermes_user::service_register("calculator") == Err(Error::AlreadyExists));
    let wild = (usize::MAX - 0xfff) as *const u8;
    // SAFETY: never actually read, as the kernel refuses it.
    let wild = unsafe { core::slice::from_raw_parts(wild, 8) };
    check(hermes_user::ipc_call(service, wild, &mut reply) == Err(Error::BadAddress));
    // Nor a reply going to memory the caller can read but not write.
    static READ_ONLY: [u8; 8] = [0; 8];
    // SAFETY: never actually written, as the kernel refuses it.
    let read_only = unsafe { core::slice::from_raw_parts_mut(READ_ONLY.as_ptr().cast_mut(), 8) };
    check(hermes_user::ipc_call(service, b"xx", read_only) == Err(Error::BadAddress));
    // Receiving on someone else's service isn't allowed.
    check(hermes_user::ipc_receive(service, &mut reply).err() == Some(Error::BadHandle));
    check(hermes_user::ipc_reply(0, b"") == Err(Error::BadHandle));
    hermes_user::exit(failures);
}

hermes_user::app!(name = "calculator_client", stack = 8192, priority = 12, main);
