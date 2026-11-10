//! The other machine for `tests/ipc_service`'s ICMsg tests, and the remote of `samples/ipc_ping`: it opens `ipc0`,
//! registers its endpoint, and answers every message in capitals.
#![no_std]
#![no_main]

extern crate alloc;

use alloc::vec::Vec;
use hermes::println;

include!("inbox.rs");
inbox!(remote);

fn entry() {
    let instance = hermes::ipc_service::open_instance("ipc0").expect("no ipc0");
    let endpoint = instance.register_endpoint("remote", &remote::INBOX).unwrap();
    remote::BOUND.take(hermes::time::Timeout::Forever).unwrap();
    println!("bound");
    let mut answered = 0u32;
    loop {
        let Some(message) = remote::next(1000) else {
            continue;
        };
        let answer: Vec<u8> = message.iter().map(u8::to_ascii_uppercase).collect();
        endpoint.send(&answer).unwrap();
        answered += 1;
        if answered == 100 {
            println!("answered 100 messages");
        }
    }
}

hermes::main!(entry);
