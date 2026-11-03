//! TCP and UDP echo servers, and a client for each, all in one image over loopback:
//!
//! Two server threads echo back whatever comes to port 7, one on TCP and one on UDP. The main
//! thread is the client: it sends a few messages to each, on IPv4 and on IPv6, and prints what
//! it sent and what came back. No network device is needed, so it runs on the simulator too.
//!
//!     bazel run //samples/echo_server:echo_server_qemu_riscv64
//!
//! `echo_server_dhcp` is the same with a virtio-net device on QEMU's user network: it asks for an
//! address by DHCP, pings the gateway, and echoes on the address it was given.
//!
//!     bazel run //samples/echo_server:echo_server_dhcp_qemu_riscv64
#![no_std]
#![no_main]

use core::net::{IpAddr, Ipv4Addr, SocketAddr};
use hermes::net::socket::{TcpListener, TcpStream, UdpSocket};
use hermes::sync::Semaphore;
use hermes::time::Timeout;
use hermes::{ExitCode, println};

const ECHO_PORT: u16 = 7;
const WAIT: Timeout = Timeout::from_millis(30_000);
const MESSAGES: [&str; 3] = ["hello", "echo, echo", "goodbye"];

/// How many addresses the client tries the servers on: see `hosts`.
const HOSTS: usize = if cfg!(CONFIG_NET_DHCPV4) { 1 } else { 2 };
/// How many datagrams the UDP server answers before it stops: each message on each address.
const DATAGRAMS: usize = HOSTS * MESSAGES.len();

static TCP_READY: Semaphore = Semaphore::new(0, 1);
static UDP_READY: Semaphore = Semaphore::new(0, 1);

/// Where the servers listen: on every address, which takes in both IPv4 and IPv6.
const ANYWHERE: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), ECHO_PORT);

/// Echoes each connection until its client closes it, for one connection per address.
fn tcp_server() {
    let listener = TcpListener::bind(ANYWHERE, 1).unwrap();
    TCP_READY.give();
    for _ in 0..HOSTS {
        let (mut stream, _) = listener.accept(WAIT).unwrap();
        let mut buffer = [0; 256];
        loop {
            let count = stream.read(&mut buffer, WAIT).unwrap();
            if count == 0 {
                break;
            }
            stream.write_all(&buffer[..count], WAIT).unwrap();
        }
    }
}

/// Sends every datagram back to where it came from.
fn udp_server() {
    let socket = UdpSocket::bind(ANYWHERE).unwrap();
    UDP_READY.give();
    let mut buffer = [0; 256];
    for _ in 0..DATAGRAMS {
        let (count, from) = socket.recv_from(&mut buffer, WAIT).unwrap();
        socket.send_to(&buffer[..count], from, WAIT).unwrap();
    }
}

hermes::thread!(TCP_SERVER, stack = 16384, priority = 12, tcp_server);
hermes::thread!(UDP_SERVER, stack = 16384, priority = 12, udp_server);

fn text(bytes: &[u8]) -> &str {
    core::str::from_utf8(bytes).unwrap_or("<not text>")
}

fn tcp_client(server: SocketAddr) {
    let mut stream = TcpStream::connect(server, WAIT).unwrap();
    println!("tcp: connected to {}", server);
    let mut buffer = [0; 256];
    for message in MESSAGES {
        stream.write_all(message.as_bytes(), WAIT).unwrap();
        let count = stream.read_full(&mut buffer[..message.len()], WAIT).unwrap();
        println!("tcp: sent \"{}\", got back \"{}\"", message, text(&buffer[..count]));
        assert_eq!(&buffer[..count], message.as_bytes());
    }
    stream.shutdown().unwrap();
}

fn udp_client(server: SocketAddr) {
    let local = SocketAddr::new(server.ip(), 0);
    let socket = UdpSocket::bind(local).unwrap();
    let mut buffer = [0; 256];
    for message in MESSAGES {
        socket.send_to(message.as_bytes(), server, WAIT).unwrap();
        let (count, from) = socket.recv_from(&mut buffer, WAIT).unwrap();
        println!(
            "udp: sent \"{}\", got back \"{}\" from {}",
            message,
            text(&buffer[..count]),
            from
        );
        assert_eq!(&buffer[..count], message.as_bytes());
    }
}

/// Where the client finds the servers: on loopback, by each family.
#[cfg(not(CONFIG_NET_DHCPV4))]
fn hosts() -> [IpAddr; HOSTS] {
    [
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        IpAddr::V6(core::net::Ipv6Addr::LOCALHOST),
    ]
}

/// Or, with a network, on the address its DHCP server hands out.
#[cfg(CONFIG_NET_DHCPV4)]
fn hosts() -> [IpAddr; HOSTS] {
    let interface = hermes::net::attach("eth0").unwrap();
    interface.start_dhcp().unwrap();
    let config = interface.wait_for_ipv4(WAIT).unwrap();
    println!("dhcp: got {}/{}", config.address, config.prefix);
    if let Some(gateway) = config.gateway {
        hermes::net::ping(IpAddr::V4(gateway), 32, WAIT).unwrap();
        println!("ping: the gateway at {} answered", gateway);
    }
    [IpAddr::V4(config.address)]
}

fn entry() {
    println!("Hermes echo server sample, on port {}", ECHO_PORT);
    let hosts = hosts();
    TCP_SERVER.start();
    UDP_SERVER.start();
    TCP_READY.take(WAIT).unwrap();
    UDP_READY.take(WAIT).unwrap();
    for host in hosts {
        let server = SocketAddr::new(host, ECHO_PORT);
        tcp_client(server);
        udp_client(server);
    }
    TCP_SERVER.join();
    UDP_SERVER.join();
    println!("{} messages on TCP and {} on UDP, all back whole", DATAGRAMS, DATAGRAMS);
    hermes::exit(ExitCode::Success);
}

hermes::main!(entry);
