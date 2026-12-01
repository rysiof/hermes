//! Multicast groups against Linux and scapy: `tools/net_peer/mcast_peer.py`, on a tap device in a namespace
//! of the run's own, drives this image by commands to its control port. The image joins 239.1.2.3 and
//! ff12::4321 and echoes what comes to them; the peer checks every IGMP and MLD message it sends with scapy,
//! queries it as IGMPv3, IGMPv2, MLDv2 and MLDv1 queriers would, has Linux's own sockets send to the groups and
//! to ones it isn't in, and has it send to groups Linux has joined. Where the device has a multicast filter,
//! a frame to a group it isn't in never gets as far as the stack.
#![no_std]
#![no_main]

use core::fmt::Write;
use core::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use hermes::net::Ipv4Config;
use hermes::net::socket::{SocketError, UdpSocket};
use hermes::time::Timeout;

const OUR_IP: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 2);
const PEER_IP: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 1);
const GROUP4: Ipv4Addr = Ipv4Addr::new(239, 1, 2, 3);
const GROUP6: Ipv6Addr = Ipv6Addr::new(0xff12, 0, 0, 0, 0, 0, 0, 0x4321);
const CONTROL: u16 = 7001;
const PEER_CONTROL: u16 = 7000;
const DATA4: u16 = 5000;
const DATA6: u16 = 5001;
const LONG: Timeout = Timeout::from_millis(240_000);

/// Echoes anything that's come to a group back to whoever sent it.
fn echo(socket: &UdpSocket) {
    let mut buffer = [0; 256];
    while let Ok((count, from)) = socket.recv_from(&mut buffer, Timeout::NoWait) {
        let mut reply = [0; 300];
        reply[..5].copy_from_slice(b"echo:");
        reply[5..5 + count].copy_from_slice(&buffer[..count]);
        let _ = socket.send_to(&reply[..5 + count], from, Timeout::from_millis(1000));
    }
}

/// A reply of up to 128 bytes, written as text.
struct Reply {
    bytes: [u8; 128],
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

fn group_of(word: &str) -> IpAddr {
    word.parse().ok().filter(|group: &IpAddr| group.is_multicast()).unwrap()
}

hermes::ktest! {
    fn it_joins_reports_answers_and_filters_as_linux_and_scapy_expect() {
        let interface = hermes::net::attach("eth0").unwrap();
        interface
            .set_ipv4(Some(Ipv4Config {
                address: OUR_IP,
                prefix: 24,
                gateway: None,
                dns: None,
            }))
            .unwrap();
        interface
            .wait_for_ipv6(Timeout::from_millis(10_000), |address| address.is_unicast_link_local())
            .unwrap();
        let data4 = UdpSocket::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), DATA4)).unwrap();
        let data6 = UdpSocket::bind(SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), DATA6)).unwrap();
        data4.join_multicast(interface, IpAddr::V4(GROUP4)).unwrap();
        data6.join_multicast(interface, IpAddr::V6(GROUP6)).unwrap();
        assert!(interface.hears(IpAddr::V4(GROUP4)));
        assert!(interface.hears(IpAddr::V6(GROUP6)));
        assert_eq!(
            data4.join_multicast(interface, IpAddr::V4(GROUP4)),
            Err(SocketError::AddressInUse),
            "twice on one socket"
        );

        let control = UdpSocket::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), CONTROL)).unwrap();
        let sender = UdpSocket::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0)).unwrap();
        let sender6 = UdpSocket::bind(SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0)).unwrap();
        let peer = SocketAddr::new(IpAddr::V4(PEER_IP), PEER_CONTROL);
        let mut command = [0; 128];
        let mut heard = false;
        let mut last_hello = None;
        for _ in 0..1_000_000 {
            echo(&data4);
            echo(&data6);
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
            let text = core::str::from_utf8(&command[..count]).unwrap_or("");
            let mut words = text.split(' ');
            let mut reply = Reply {
                bytes: [0; 128],
                length: 0,
            };
            match (words.next(), words.next(), words.next()) {
                (Some("stats"), _, _) => {
                    let stats = hermes::net::stats();
                    let _ = write!(reply, "stats {} {}", stats.not_for_us, stats.frames_in);
                }
                (Some("leave"), Some(group), _) => {
                    let group = group_of(group);
                    let socket = if group.is_ipv4() { &data4 } else { &data6 };
                    let result = socket.leave_multicast(interface, group);
                    assert!(!interface.hears(group));
                    let _ = write!(reply, "leave {result:?}");
                }
                (Some("join"), Some(group), _) => {
                    let group = group_of(group);
                    let socket = if group.is_ipv4() { &data4 } else { &data6 };
                    let _ = write!(reply, "join {:?}", socket.join_multicast(interface, group));
                }
                (Some("send"), Some(group), Some(port)) => {
                    let group = group_of(group);
                    let to = SocketAddr::new(group, port.parse().unwrap());
                    let socket = if group.is_ipv4() { &sender } else { &sender6 };
                    let _ = write!(reply, "send {:?}", socket.send_to(b"from hermes", to, LONG));
                }
                (Some("done"), _, _) => {
                    control.send_to(b"bye", peer, LONG).unwrap();
                    control.flush(LONG).unwrap();
                    hermes::println!("HERMES-MCAST-DONE");
                    return;
                }
                _ => {
                    let _ = write!(reply, "what?");
                }
            }
            control.send_to(&reply.bytes[..reply.length], peer, LONG).unwrap();
        }
        panic!("the peer never finished");
    }
}

hermes::ktest_main!("net_multicast");
