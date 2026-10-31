//! A module in user mode asks the telemetry service, hostile arguments and all. Exits with how many
//! checks failed. `tests/telemetry` sets `test.fixed` before loading it.
#![no_std]
#![no_main]

use hermes_user::Error;
use hermes_user::telemetry::{END, Kind, OP_GET, parse_reply, read_request};

const WILD: usize = usize::MAX - 0xfff;

fn main() {
    let mut failures = 0;
    let mut check = |ok: bool| {
        if !ok {
            failures += 1;
        }
    };
    let service = hermes_user::service_lookup("telemetry").unwrap();

    // Paging through all of it finds what the kernel set up, with the kernel's own in there too.
    let (mut cursor, mut fixed, mut uptime, mut pages) = (0, None, false, 0);
    let mut reply = [0u8; 96];
    loop {
        let Ok(len) = hermes_user::ipc_call(service, &read_request(cursor), &mut reply) else {
            hermes_user::exit(100);
        };
        let Ok(parsed) = parse_reply(&reply[..len]) else {
            hermes_user::exit(101);
        };
        for entry in parsed.entries() {
            let Ok(entry) = entry else {
                hermes_user::exit(102);
            };
            if entry.name == "test.fixed" {
                fixed = Some((entry.kind, entry.value));
            }
            uptime |= entry.name == "kernel.uptime_ms";
        }
        pages += 1;
        if parsed.next == END {
            break;
        }
        cursor = parsed.next;
    }
    check(fixed == Some((Kind::Counter, 1234)));
    check(uptime);
    check(pages > 1);

    // One by name.
    let mut request = [0u8; 16];
    request[0] = OP_GET;
    request[1..11].copy_from_slice(b"test.fixed");
    let len = hermes_user::ipc_call(service, &request[..11], &mut reply).unwrap_or(0);
    check(parse_reply(&reply[..len]).is_ok_and(|r| {
        r.entries()
            .next()
            .is_some_and(|e| e.is_ok_and(|e| e.name == "test.fixed" && e.value == 1234))
    }));

    // What the service refuses, and what never gets as far as the service.
    check(hermes_user::ipc_call(service, b"\x07", &mut reply) == Err(Error::Invalid));
    check(hermes_user::ipc_call(service, &read_request(0), &mut reply[..4]) == Err(Error::TooBig));
    // SAFETY: never actually read or written, as the kernel refuses them.
    let wild_read = unsafe { core::slice::from_raw_parts(WILD as *const u8, 8) };
    let wild_write = unsafe { core::slice::from_raw_parts_mut(WILD as *mut u8, 64) };
    check(hermes_user::ipc_call(service, wild_read, &mut reply) == Err(Error::BadAddress));
    check(hermes_user::ipc_call(service, &read_request(0), wild_write) == Err(Error::BadAddress));
    // A reply can't be aimed at read-only memory.
    static READ_ONLY: [u8; 64] = [0; 64];
    // SAFETY: never actually written, as the kernel refuses it.
    let read_only = unsafe { core::slice::from_raw_parts_mut(READ_ONLY.as_ptr().cast_mut(), 64) };
    check(hermes_user::ipc_call(service, &read_request(0), read_only) == Err(Error::BadAddress));
    // Nor can anyone else answer in its name.
    check(hermes_user::service_register("telemetry") == Err(Error::AlreadyExists));
    check(hermes_user::ipc_receive(service, &mut reply).err() == Some(Error::BadHandle));
    hermes_user::exit(failures);
}

hermes_user::app!(name = "telemetry_client", stack = 8192, priority = 12, main);
