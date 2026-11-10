//! The other machine for `tests/ipc_service:rpmsg`, RPMsg's remote: it registers two endpoints, which the name
//! service announces to the host, and answers on `upper` in capitals and on `count` with how many bytes came.
#![no_std]
#![no_main]

extern crate alloc;

use alloc::format;
use alloc::vec::Vec;
use hermes::println;
use hermes::time::Timeout;

include!("inbox.rs");
inbox!(upper);
inbox!(count);

fn entry() {
    let instance = hermes::ipc_service::open_instance("ipc0").expect("no ipc0");
    println!("the host's rings are ready");
    let upper_endpoint = instance.register_endpoint("upper", &upper::INBOX).unwrap();
    let count_endpoint = instance.register_endpoint("count", &count::INBOX).unwrap();
    upper::BOUND.take(Timeout::Forever).unwrap();
    count::BOUND.take(Timeout::Forever).unwrap();
    println!("both bound");
    let mut answered = 0u32;
    loop {
        let mut any = false;
        if let Some(message) = upper::next(10) {
            let answer: Vec<u8> = message.iter().map(u8::to_ascii_uppercase).collect();
            upper_endpoint.send(&answer).unwrap();
            any = true;
        }
        if let Some(message) = count::next(10) {
            count_endpoint
                .send(format!("{} bytes", message.len()).as_bytes())
                .unwrap();
            any = true;
        }
        if any {
            answered += 1;
            if answered == 100 {
                println!("answered 100 messages");
            }
        }
    }
}

hermes::main!(entry);
