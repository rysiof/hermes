//! Ping over Zephyr's IPC service, as its `samples/subsys/ipc/ipc_service/icmsg` has it, but between two machines:
//! this one and `remote.rs` in a QEMU of its own, on one ivshmem, with ICMsg's packet buffers in the shared memory
//! and the doorbell to signal them. It sends numbered pings, each answered by the other machine in capitals, and
//! says how long the round trips took.
#![no_std]
#![no_main]

use hermes::ipc_service::Receiver;
use hermes::println;
use hermes::sync::{Locked, Semaphore};
use hermes::time::Timeout;

static BOUND: Semaphore = Semaphore::new(0, 1);
static ANSWERED: Semaphore = Semaphore::new(0, 1);
static ANSWER: Locked<([u8; 64], usize)> = Locked::new(([0; 64], 0));

struct Ping;

impl Receiver for Ping {
    fn bound(&self) {
        BOUND.give();
    }
    fn received(&self, data: &[u8]) {
        let mut answer = ANSWER.lock(Timeout::Forever).unwrap();
        let length = data.len().min(64);
        answer.0[..length].copy_from_slice(&data[..length]);
        answer.1 = length;
        ANSWERED.give();
    }
}

static PING: Ping = Ping;

fn entry() {
    println!("Hermes IPC service ping, ICMsg over ivshmem");
    let ivshmem = hermes::ivshmem::get("ivshmem0").expect("no ivshmem");
    println!(
        "ivshmem: {} KiB shared, this machine's ID {}, {} vectors",
        ivshmem.mem().1 / 1024,
        ivshmem.id(),
        ivshmem.vectors()
    );
    let instance = hermes::ipc_service::open_instance("ipc0").expect("no ipc0");
    let endpoint = instance.register_endpoint("ping", &PING).unwrap();
    BOUND.take(Timeout::Forever).unwrap();
    println!("bound to the other machine");
    let started = hermes::time::uptime_millis();
    for round in 1..=10 {
        let mut message = [0u8; 32];
        let ping = format_ping(&mut message, round);
        endpoint.send(ping).unwrap();
        ANSWERED.take(Timeout::from_millis(10_000)).expect("no answer");
        let answer = ANSWER.lock(Timeout::Forever).unwrap();
        let text = core::str::from_utf8(&answer.0[..answer.1]).unwrap_or("?");
        println!("sent {:?}, got {:?}", core::str::from_utf8(ping).unwrap(), text);
    }
    println!("10 round trips in {} ms", hermes::time::uptime_millis() - started);
    println!("done");
    // The service's thread, and the other machine, would go on forever.
    hermes::exit(hermes::ExitCode::Success);
}

/// "ping N" into `out`.
fn format_ping(out: &mut [u8; 32], round: u32) -> &[u8] {
    use core::fmt::Write;
    struct Into<'a>(&'a mut [u8], usize);
    impl Write for Into<'_> {
        fn write_str(&mut self, s: &str) -> core::fmt::Result {
            let end = self.1 + s.len();
            self.0
                .get_mut(self.1..end)
                .ok_or(core::fmt::Error)?
                .copy_from_slice(s.as_bytes());
            self.1 = end;
            Ok(())
        }
    }
    let mut into = Into(out, 0);
    let _ = write!(into, "ping {round}");
    let length = into.1;
    &out[..length]
}

hermes::main!(entry);
