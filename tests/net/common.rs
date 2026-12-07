// What talking to tools/net_peer takes, for images that have it on the far side of QEMU's slirp.

use core::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use core::sync::atomic::{AtomicBool, Ordering};
use hermes::net::Interface;
use hermes::net::socket::TcpStream;
use hermes::sync::Locked;
use hermes::time::Timeout;

/// However slow the machine's being. Nothing's expected to take this long: it's what a test fails after.
const LONG: Timeout = Timeout::from_millis(120_000);
const HOST: IpAddr = IpAddr::V4(Ipv4Addr::new(10, 0, 2, 2));
#[allow(dead_code)]
const HOST6: IpAddr = IpAddr::V6(Ipv6Addr::new(0xfec0, 0, 0, 0, 0, 0, 0, 2));

static CONTROL: Locked<Option<TcpStream>> = Locked::new(None);
static UP: AtomicBool = AtomicBool::new(false);

/// Up and with an address from QEMU's DHCP server, the first time, and just handed over after that.
fn interface() -> Interface {
    if !UP.swap(true, Ordering::Relaxed) {
        let interface = hermes::net::attach("eth0").unwrap();
        interface.start_dhcp().unwrap();
        interface.wait_for_ipv4(LONG).unwrap();
        return interface;
    }
    hermes::net::interface(0).unwrap()
}

fn control_port() -> u16 {
    let mac = interface().mac();
    u16::from_be_bytes([mac[4], mac[5]])
}

/// Asks the peer something on its control connection, and returns its answer of one line.
fn ask<'a>(question: &str, answer: &'a mut [u8]) -> &'a str {
    let port = control_port();
    let mut guard = CONTROL.lock(LONG).unwrap();
    if guard.is_none() {
        *guard = Some(TcpStream::connect(SocketAddr::new(HOST, port), LONG).unwrap());
    }
    let stream = guard.as_mut().unwrap();
    stream.write_all(question.as_bytes(), LONG).unwrap();
    stream.write_all(b"\n", LONG).unwrap();
    let mut length = 0;
    loop {
        assert!(length < answer.len(), "an answer too long");
        let count = stream.read(&mut answer[length..length + 1], LONG).unwrap();
        assert_ne!(count, 0, "the peer went away");
        if answer[length] == b'\n' {
            break;
        }
        length += 1;
    }
    core::str::from_utf8(&answer[..length]).unwrap()
}

/// Which port one of its services has.
fn port_of(service: &str) -> u16 {
    let mut answer = [0; 512];
    let line = ask("ports", &mut answer);
    for pair in line.split(' ') {
        let (name, value) = pair.split_once('=').unwrap();
        if name == service {
            return value.parse().unwrap();
        }
    }
    panic!("no service called {service}");
}

#[allow(dead_code)]
fn service(name: &str) -> SocketAddr {
    SocketAddr::new(HOST, port_of(name))
}

#[allow(dead_code)]
fn host_has_ipv6() -> bool {
    port_of("v6") != 0
}

/// A line's worth of `format!`, with no allocator to do it. Writes at the start of a buffer.
struct Text<'a> {
    buffer: &'a mut [u8],
    length: usize,
}

impl core::fmt::Write for Text<'_> {
    fn write_str(&mut self, text: &str) -> core::fmt::Result {
        let end = self.length + text.len();
        self.buffer.get_mut(self.length..end).ok_or(core::fmt::Error)?.copy_from_slice(text.as_bytes());
        self.length = end;
        Ok(())
    }
}

fn format_into<'a>(buffer: &'a mut [u8], arguments: core::fmt::Arguments<'_>) -> &'a str {
    let mut text = Text { buffer, length: 0 };
    core::fmt::Write::write_fmt(&mut text, arguments).unwrap();
    let length = text.length;
    core::str::from_utf8(&text.buffer[..length]).unwrap()
}

/// The stream both ends agree on: xorshift32, a byte at a time.
#[derive(Clone, Copy)]
struct Stream(u32);

impl Stream {
    fn new(seed: u32) -> Self {
        Self(seed | 1)
    }

    fn fill(&mut self, out: &mut [u8]) {
        for byte in out {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 17;
            self.0 ^= self.0 << 5;
            *byte = self.0 as u8;
        }
    }
}
