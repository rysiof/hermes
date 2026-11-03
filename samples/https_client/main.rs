//! An HTTPS client, and what it won't trust: a page fetched over TLS 1.3 from a server on the host, by
//! OpenSSL, with its certificate checked against an anchor built into the image, and then a server whose
//! certificate is from a CA that isn't, which is refused before a byte of the request goes.
//!
//! The host is `tools/net_peer`, reached through QEMU's user network at 10.0.2.2. Its ports change each
//! run, so the image asks for them, on the port the low two bytes of its MAC address say: that's the test
//! bench's arrangement. An application would connect to port 443 of a name it looked up by DNS.
//!
//! Keys come from the CSPRNG, which virtio-rng seeds, so this runs where there's both.
//!
//!     bazel run //samples/https_client:https_client_qemu_riscv64
#![no_std]
#![no_main]

use core::net::{IpAddr, Ipv4Addr, SocketAddr};
use hermes::net::http;
use hermes::net::socket::TcpStream;
use hermes::net::tls::{ClientConfig, TlsStream};
use hermes::time::Timeout;
use hermes::{ExitCode, println};

const WAIT: Timeout = Timeout::from_millis(60_000);
const HOST: IpAddr = IpAddr::V4(Ipv4Addr::new(10, 0, 2, 2));

/// The test bench's ports for `https` and `tls-other`, from its control port.
fn ports(interface: &hermes::net::Interface) -> (u16, u16) {
    let mac = interface.mac();
    let control = SocketAddr::new(HOST, u16::from_be_bytes([mac[4], mac[5]]));
    let mut stream = TcpStream::connect(control, WAIT).unwrap();
    stream.write_all(b"tls-ports\n", WAIT).unwrap();
    let mut line = [0; 512];
    let mut length = 0;
    while length == 0 || line[length - 1] != b'\n' {
        let count = stream.read(&mut line[length..], WAIT).unwrap();
        assert!(count > 0, "the bench went away");
        length += count;
    }
    let line = core::str::from_utf8(&line[..length - 1]).unwrap();
    let port = |name: &str| {
        let pair = line
            .split(' ')
            .find(|pair| pair.split('=').next() == Some(name))
            .unwrap();
        pair.split('=').nth(1).unwrap().parse().unwrap()
    };
    (port("https"), port("tls-other"))
}

fn entry() {
    println!("Hermes HTTPS client sample");
    let interface = hermes::net::attach("eth0").unwrap();
    interface.start_dhcp().unwrap();
    interface.wait_for_ipv4(WAIT).unwrap();
    let (https, other) = ports(&interface);

    let config = ClientConfig::new("peer.test", hermes_test_certs::ANCHORS);
    let start = hermes::time::uptime_millis();
    let stream = TlsStream::connect(SocketAddr::new(HOST, https), config, WAIT).unwrap();
    println!(
        "handshake with {:?} in {} ms",
        stream.suite().unwrap(),
        hermes::time::uptime_millis() - start
    );
    stream.close(WAIT).unwrap();

    let mut body = [0; 256];
    let response = http::request_tls(
        SocketAddr::new(HOST, https),
        config,
        "GET",
        "/hello",
        &[],
        &mut body,
        WAIT,
    )
    .unwrap();
    let text = core::str::from_utf8(&body[..response.length]).unwrap();
    println!(
        "GET https://peer.test/hello -> {}: {}",
        response.status,
        text.trim_end()
    );

    match TlsStream::connect(SocketAddr::new(HOST, other), config, WAIT) {
        Ok(_) => println!("a server nobody vouches for was trusted"),
        Err(error) => println!("a server nobody vouches for: {error:?}"),
    }
    println!("done");
    hermes::exit(ExitCode::Success);
}

hermes::main!(entry);
