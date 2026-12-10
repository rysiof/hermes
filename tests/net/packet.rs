//! Packet sockets against Linux's: `tools/net_peer/packet_peer.py` has Linux's own `AF_PACKET` sockets on the
//! run's tap device send frames of experimental types 0x88b5, 0x88b6 and 0x88b7. This image has a raw socket for
//! 0x88b5, which echoes whole frames back with the addresses turned round, a datagram socket for 0x88b6, which
//! echoes what's after the header to whoever sent it, and an `ETH_P_ALL` one, which counts everything; and no
//! socket for 0x88b7, which nothing must see but `ETH_P_ALL`.
#![no_std]
#![no_main]

use core::fmt::Write;
use core::net::{IpAddr, Ipv4Addr, SocketAddr};
use hermes::net::Ipv4Config;
use hermes::net::socket::{ETH_P_ALL, PacketKind, PacketSocket, SocketError, UdpSocket};
use hermes::time::Timeout;

const OUR_IP: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 2);
const PEER: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 1);
const RAW: u16 = 0x88b5;
const DATAGRAM: u16 = 0x88b6;
const UNWANTED: u16 = 0x88b7;
const LONG: Timeout = Timeout::from_millis(240_000);

struct Reply {
    bytes: [u8; 96],
    length: usize,
}

impl Write for Reply {
    fn write_str(&mut self, text: &str) -> core::fmt::Result {
        let end = (self.length + text.len()).min(self.bytes.len());
        self.bytes[self.length..end].copy_from_slice(&text.as_bytes()[..end - self.length]);
        self.length = end;
        Ok(())
    }
}

#[derive(Default)]
struct Counts {
    raw: u32,
    raw_wrong: u32,
    datagram: u32,
    all: u32,
    all_unwanted: u32,
}

hermes::ktest! {
    fn linux_af_packet_sockets_talk_to_ours() {
        let interface = hermes::net::attach("eth0").unwrap();
        interface.set_ipv4(Some(Ipv4Config { address: OUR_IP, prefix: 24, gateway: None, dns: None })).unwrap();
        let mac = interface.mac();
        let raw = PacketSocket::bind(PacketKind::Raw, RAW, Some(interface)).unwrap();
        let datagram = PacketSocket::bind(PacketKind::Datagram, DATAGRAM, None).unwrap();
        let all = PacketSocket::bind(PacketKind::Raw, ETH_P_ALL, Some(interface)).unwrap();
        let control = UdpSocket::bind(SocketAddr::new(IpAddr::V4(OUR_IP), 7001)).unwrap();
        let peer = SocketAddr::new(IpAddr::V4(PEER), 7000);
        let mut counts = Counts::default();
        let mut frame = [0; 1514];
        let mut command = [0; 64];
        let mut heard = false;
        let mut last_hello = None;
        loop {
            while let Ok((count, from)) = raw.recv_from(&mut frame, Timeout::NoWait) {
                counts.raw += 1;
                if from.protocol != RAW || frame[12..14] != RAW.to_be_bytes() {
                    counts.raw_wrong += 1;
                    continue;
                }
                let (dst, src) = (from.mac, mac);
                frame[..6].copy_from_slice(&dst);
                frame[6..12].copy_from_slice(&src);
                raw.send_to(&frame[..count], None, LONG).unwrap();
            }
            while let Ok((count, from)) = datagram.recv_from(&mut frame, Timeout::NoWait) {
                counts.datagram += 1;
                datagram.send_to(&frame[..count], Some(from), LONG).unwrap();
            }
            while let Ok((_, from)) = all.recv_from(&mut frame, Timeout::NoWait) {
                counts.all += 1;
                counts.all_unwanted += u32::from(from.protocol == UNWANTED);
            }
            if !heard && last_hello.is_none_or(|at| hermes::time::uptime_millis() - at > 500) {
                control.send_to(b"hello", peer, LONG).unwrap();
                last_hello = Some(hermes::time::uptime_millis());
            }
            let count = match control.recv_from(&mut command, Timeout::from_millis(5)) {
                Ok((count, _)) => count,
                Err(SocketError::TimedOut) => continue,
                Err(error) => panic!("control: {error:?}"),
            };
            heard = true;
            let mut reply = Reply { bytes: [0; 96], length: 0 };
            match &command[..count] {
                b"stats" => {
                    let _ = write!(
                        reply,
                        "stats {} {} {} {} {}",
                        counts.raw, counts.raw_wrong, counts.datagram, counts.all, counts.all_unwanted
                    );
                }
                b"done" => {
                    control.send_to(b"bye", peer, LONG).unwrap();
                    control.flush(LONG).unwrap();
                    hermes::println!("HERMES-PACKET-DONE");
                    return;
                }
                _ => {
                    let _ = write!(reply, "what?");
                }
            }
            control.send_to(&reply.bytes[..reply.length], peer, LONG).unwrap();
        }
    }
}

hermes::ktest_main!("net_packet");
