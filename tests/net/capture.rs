//! Capture against tcpdump: `tools/net_peer/capture_peer.py` collects the frames this image captures of its own
//! interface, in datagrams to port 4242, while Linux pings it and has it echo UDP, and Linux's own packet socket
//! sees the same frames on the tap device. The collection, written as a pcap file, has to be what tcpdump reads
//! as those pings and datagrams, and each of those frames has to be one Linux saw.
#![no_std]
#![no_main]

use core::net::{IpAddr, Ipv4Addr, SocketAddr};
use hermes::net::socket::{SocketError, UdpSocket};
use hermes::net::Ipv4Config;
use hermes::time::Timeout;

const OUR_IP: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 2);
const PEER: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 1);
const LONG: Timeout = Timeout::from_millis(240_000);

/// Says `word` to the peer until it says `answer`. The last word above all can be lost without that: flushing only
/// hands it to the device, and QEMU can be gone before it has sent it.
fn say(control: &UdpSocket, word: &[u8], answer: &[u8]) {
    let mut heard = [0; 64];
    loop {
        control
            .send_to(word, SocketAddr::new(IpAddr::V4(PEER), 7000), LONG)
            .unwrap();
        match control.recv_from(&mut heard, Timeout::from_millis(500)) {
            Ok((count, _)) if &heard[..count] == answer => return,
            Ok(_) | Err(SocketError::TimedOut) => {}
            Err(error) => panic!("control: {error:?}"),
        }
    }
}

hermes::ktest! {
    fn tcpdump_reads_what_it_captures() {
        let interface = hermes::net::attach("eth0").unwrap();
        interface.set_ipv4(Some(Ipv4Config { address: OUR_IP, prefix: 24, gateway: None, dns: None })).unwrap();
        let collector = UdpSocket::bind(SocketAddr::new(IpAddr::V4(OUR_IP), 0)).unwrap();
        collector.connect(SocketAddr::new(IpAddr::V4(PEER), 4242)).unwrap();
        collector.capture(Some(interface)).unwrap();
        let echo = UdpSocket::bind(SocketAddr::new(IpAddr::V4(OUR_IP), 7)).unwrap();
        let control = UdpSocket::bind(SocketAddr::new(IpAddr::V4(OUR_IP), 7001)).unwrap();
        let peer = SocketAddr::new(IpAddr::V4(PEER), 7000);
        let mut buffer = [0; 512];
        let mut last_hello = None;
        let mut heard = false;
        loop {
            while let Ok((count, from)) = echo.recv_from(&mut buffer, Timeout::NoWait) {
                echo.send_to(&buffer[..count], from, LONG).unwrap();
            }
            if !heard && last_hello.is_none_or(|at| hermes::time::uptime_millis() - at > 500) {
                control.send_to(b"hello", peer, LONG).unwrap();
                last_hello = Some(hermes::time::uptime_millis());
            }
            match control.recv_from(&mut buffer, Timeout::from_millis(5)) {
                Ok((count, _)) if &buffer[..count] == b"done" => break,
                Ok(_) => heard = true,
                Err(SocketError::TimedOut) => {}
                Err(error) => panic!("control: {error:?}"),
            }
        }
        hermes::net::capture_stop();
        collector.flush(LONG).unwrap();
        say(&control, b"bye", b"heard");
        hermes::println!("captured, {} lost", hermes::net::stats().capture_dropped);
    }
}

hermes::ktest_main!("net_capture");
