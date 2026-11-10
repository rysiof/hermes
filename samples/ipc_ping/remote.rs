//! The other machine of `samples/ipc_ping`: it answers every ping in capitals.
#![no_std]
#![no_main]

use hermes::ipc_service::Receiver;
use hermes::println;
use hermes::sync::{Locked, Semaphore};
use hermes::time::Timeout;

static BOUND: Semaphore = Semaphore::new(0, 1);
static CAME: Semaphore = Semaphore::new(0, 100);
static MESSAGE: Locked<([u8; 64], usize)> = Locked::new(([0; 64], 0));

struct Answer;

impl Receiver for Answer {
    fn bound(&self) {
        BOUND.give();
    }
    fn received(&self, data: &[u8]) {
        let mut message = MESSAGE.lock(Timeout::Forever).unwrap();
        let length = data.len().min(64);
        message.0[..length].copy_from_slice(&data[..length]);
        message.1 = length;
        CAME.give();
    }
}

static ANSWER: Answer = Answer;

fn entry() {
    let instance = hermes::ipc_service::open_instance("ipc0").expect("no ipc0");
    let endpoint = instance.register_endpoint("pong", &ANSWER).unwrap();
    BOUND.take(Timeout::Forever).unwrap();
    println!("bound");
    let mut answered = 0;
    loop {
        if CAME.take(Timeout::from_millis(1000)).is_err() {
            continue;
        }
        let (mut bytes, length) = *MESSAGE.lock(Timeout::Forever).unwrap();
        bytes[..length].make_ascii_uppercase();
        endpoint.send(&bytes[..length]).unwrap();
        answered += 1;
        if answered == 10 {
            println!("answered 10 pings");
        }
    }
}

hermes::main!(entry);
