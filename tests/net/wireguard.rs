//! WireGuard against Linux's own, the kernel's wg0 in a user and network namespace of the peer's (tools/net_peer's
//! wg_peer), through QEMU's slirp: the image initiates and sends UDP inside the tunnel to an echo service behind
//! wg0, of several sizes; then Linux forgets the image and sends to it, so that Linux initiates and the image
//! answers as responder and echoes back. What Linux says it saw of the peer is checked too. See DESIGN.md §7.79.
#![no_std]
#![no_main]

use hermes::net::socket::UdpSocket;
use hermes::net::wireguard::{Config, WgTunnel};
use hermes::println;
use hermes::sync::Semaphore;

include!("common.rs");

const IMAGE: [u8; 4] = [10, 9, 0, 2];
const LINUX: [u8; 4] = [10, 9, 0, 1];

fn checksum(data: &[u8]) -> u16 {
    let mut sum = 0u32;
    for pair in data.chunks(2) {
        sum += u32::from(u16::from_be_bytes([pair[0], *pair.get(1).unwrap_or(&0)]));
    }
    while sum > 0xffff {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    !(sum as u16)
}

/// An IPv4 packet with UDP in it, its checksum 0 (none, as IPv4 allows), into `out`: its length.
fn udp_packet(out: &mut [u8], from: ([u8; 4], u16), to: ([u8; 4], u16), payload: &[u8]) -> usize {
    let total = 28 + payload.len();
    out[..28].fill(0);
    out[0] = 0x45;
    out[2..4].copy_from_slice(&(total as u16).to_be_bytes());
    out[8] = 64;
    out[9] = 17;
    out[12..16].copy_from_slice(&from.0);
    out[16..20].copy_from_slice(&to.0);
    let sum = checksum(&out[..20]);
    out[10..12].copy_from_slice(&sum.to_be_bytes());
    out[20..22].copy_from_slice(&from.1.to_be_bytes());
    out[22..24].copy_from_slice(&to.1.to_be_bytes());
    out[24..26].copy_from_slice(&((8 + payload.len()) as u16).to_be_bytes());
    out[28..total].copy_from_slice(payload);
    total
}

/// The UDP in an IPv4 packet: (source, destination, payload).
fn parse(packet: &[u8]) -> (([u8; 4], u16), ([u8; 4], u16), &[u8]) {
    assert_eq!(packet[0], 0x45, "not IPv4 without options");
    assert_eq!(packet[9], 17, "not UDP");
    assert_eq!(checksum(&packet[..20]), 0, "a bad header checksum");
    let total = usize::from(u16::from_be_bytes([packet[2], packet[3]]));
    let from = (
        packet[12..16].try_into().unwrap(),
        u16::from_be_bytes([packet[20], packet[21]]),
    );
    let to = (
        packet[16..20].try_into().unwrap(),
        u16::from_be_bytes([packet[22], packet[23]]),
    );
    (from, to, &packet[28..total])
}

fn hex_into<'a>(bytes: &[u8], out: &'a mut [u8; 64]) -> &'a str {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    for (at, byte) in bytes.iter().enumerate() {
        out[2 * at] = HEX[usize::from(byte >> 4)];
        out[2 * at + 1] = HEX[usize::from(byte & 15)];
    }
    core::str::from_utf8(out).unwrap()
}

fn unhex(text: &str) -> [u8; 32] {
    let digit = |c: u8| if c.is_ascii_digit() { c - b'0' } else { c - b'a' + 10 };
    core::array::from_fn(|i| digit(text.as_bytes()[2 * i]) << 4 | digit(text.as_bytes()[2 * i + 1]))
}

static RESPONDED: Semaphore = Semaphore::new(0, 1);

hermes::ktest! {
    fn linux_wireguard_both_ways() {
        let _ = interface();
        let mut private = [0u8; 32];
        hermes::crypto::rng::fill(&mut private).unwrap();
        let public = hermes_crypto::x25519::SecretKey::from_bytes(private).public_key();
        let mut answer = [0; 512];
        let mut key_hex = [0; 64];
        let mut question = [0; 160];
        let question = format_into(&mut question, format_args!("wg-setup {} 51820", hex_into(&public, &mut key_hex)));
        let line = ask(question, &mut answer);
        let (peer_key, outer_port) = line.split_once(' ').unwrap_or_else(|| panic!("{line}"));
        let config = Config {
            private_key: private,
            peer_public_key: unhex(peer_key),
            preshared_key: [0; 32],
        };
        let socket = UdpSocket::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 51820)).unwrap();
        let endpoint = SocketAddr::new(HOST, outer_port.parse().unwrap());
        let mut tunnel = WgTunnel::new(socket, endpoint, &config, 1_798_000_000).unwrap();
        let start = hermes::time::uptime_millis();
        tunnel.connect(LONG).unwrap();
        println!("wireguard: handshake with Linux in {} ms", hermes::time::uptime_millis() - start);
        let mut packet = [0u8; 1500];
        let mut back = [0u8; 1500];
        for (round, size) in [1usize, 15, 16, 17, 100, 1000, 1392].into_iter().enumerate() {
            let mut payload = [0u8; 1392];
            Stream::new(round as u32 + 1).fill(&mut payload[..size]);
            let length = udp_packet(&mut packet, (IMAGE, 4000), (LINUX, 7), &payload[..size]);
            tunnel.send(&packet[..length], LONG).unwrap();
            let got = tunnel.recv(&mut back, LONG).unwrap();
            let (from, to, echoed) = parse(&back[..got]);
            assert_eq!((from, to), ((LINUX, 7), (IMAGE, 4000)));
            assert!(echoed == &payload[..size], "{size} bytes came back different");
        }
        let line = ask("wg-stats", &mut answer);
        println!("wireguard: Linux says {line}");
        assert!(line.starts_with("handshake=1 rx=") && !line.contains("rx=0 "), "{line}");

        // Linux forgets the image and sends to it: it initiates, and the image answers as responder, on a thread of
        // its own while this one waits for the peer to say it had its echo.
        let handshakes = tunnel.handshakes;
        *TUNNEL.lock(LONG).unwrap() = Some(tunnel);
        RESPONDER.start();
        let line = ask("wg-reinit", &mut answer);
        println!("wireguard: Linux's own handshake: {line}");
        assert_eq!(line, "ok");
        RESPONDED.take(LONG).unwrap();
        assert!(TUNNEL.lock(LONG).unwrap().as_ref().unwrap().handshakes > handshakes, "no handshake as responder");

        // Linux's side moves to another address: the image's echo only reaches it if the image follows.
        PORT.store(5001, Ordering::Relaxed);
        RESPONDER2.start();
        let line = ask("wg-roam", &mut answer);
        println!("wireguard: after roaming: {line}");
        assert_eq!(line, "ok");
        RESPONDED.take(LONG).unwrap();
        let tunnel = TUNNEL.lock(LONG).unwrap().take().unwrap();
        println!("wireguard: {} datagrams dropped", tunnel.dropped);
    }
}

static TUNNEL: Locked<Option<WgTunnel>> = Locked::new(None);

hermes::thread!(RESPONDER, stack = 16384, priority = 15, responder);
hermes::thread!(RESPONDER2, stack = 16384, priority = 15, responder);
/// The port Linux's packet comes to, which the responder answers.
static PORT: core::sync::atomic::AtomicU16 = core::sync::atomic::AtomicU16::new(5000);

/// Waits for Linux's packet on its new session, and echoes it.
fn responder() {
    let mut guard = TUNNEL.lock(LONG).unwrap();
    let tunnel = guard.as_mut().unwrap();
    let mut packet = [0u8; 1500];
    let mut out = [0u8; 1500];
    loop {
        let got = tunnel.recv(&mut packet, LONG).unwrap();
        let (from, to, payload) = parse(&packet[..got]);
        if to != (IMAGE, PORT.load(Ordering::Relaxed)) {
            continue;
        }
        let length = udp_packet(&mut out, to, from, payload);
        tunnel.send(&out[..length], LONG).unwrap();
        break;
    }
    drop(guard);
    RESPONDED.give();
}

hermes::ktest_main!("net_wireguard");
