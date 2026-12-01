//! DHCPv6 against dnsmasq, and against a server for prefix delegation written with scapy's layers:
//! `tools/net_peer/dhcpv6_peer.py`, on a tap device in a namespace of the run's own. The image asks for an
//! address and a prefix, says what it got from the address it got, and then waits for the lease to be renewed
//! at T1, and says that too.
#![no_std]
#![no_main]

use core::fmt::Write;
use core::net::{IpAddr, Ipv6Addr, SocketAddr};
use hermes::net::Dhcpv6Wanted;
use hermes::net::socket::UdpSocket;
use hermes::time::Timeout;

const PEER: Ipv6Addr = Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 1);

struct Text {
    bytes: [u8; 160],
    length: usize,
}

impl Write for Text {
    fn write_str(&mut self, text: &str) -> core::fmt::Result {
        let end = (self.length + text.len()).min(self.bytes.len());
        self.bytes[self.length..end].copy_from_slice(&text.as_bytes()[..end - self.length]);
        self.length = end;
        Ok(())
    }
}

/// Says `message` to the peer until it answers, and gives the answer.
fn tell(socket: &UdpSocket, message: &[u8], tries: u32) -> [u8; 16] {
    let peer = SocketAddr::new(IpAddr::V6(PEER), 7000);
    let mut answer = [0; 16];
    for _ in 0..tries {
        // Lost while the way there's still being found: it goes again.
        let _ = socket.send_to(message, peer, Timeout::from_millis(1000));
        if let Ok((count, _)) = socket.recv_from(&mut answer, Timeout::from_millis(1000))
            && count > 0
        {
            return answer;
        }
    }
    panic!("the peer never answered");
}

hermes::ktest! {
    fn it_gets_a_lease_uses_it_and_renews_it() {
        let interface = hermes::net::attach("eth0").unwrap();
        interface
            .wait_for_ipv6(Timeout::from_millis(10_000), |address| address.is_unicast_link_local())
            .unwrap();
        interface
            .start_dhcpv6(Dhcpv6Wanted {
                address: true,
                prefix: true,
            })
            .unwrap();
        let mut lease = None;
        for _ in 0..300 {
            if let Some(found) = interface.dhcpv6_lease()
                && let Some((address, _)) = found.address
                && interface.has_ipv6(address)
            {
                lease = Some(found);
                break;
            }
            hermes::thread::sleep(100);
        }
        let lease = lease.expect("no lease in 30 s");
        let (address, expires) = lease.address.unwrap();
        hermes::println!("leased {address}, {lease:?}");

        let socket = UdpSocket::bind(SocketAddr::new(IpAddr::V6(address), 7001)).unwrap();
        let mut text = Text {
            bytes: [0; 160],
            length: 0,
        };
        let dns = lease.dns.map_or(Ipv6Addr::UNSPECIFIED, |dns| dns);
        let _ = write!(text, "bound {address} {dns}");
        if let Some((prefix, length, _)) = lease.prefix {
            let _ = write!(text, " {prefix}/{length}");
        }
        let answer = tell(&socket, &text.bytes[..text.length], 60);
        assert_eq!(&answer[..2], b"ok");

        // T1 is a minute in with dnsmasq's shortest lease, and 20 s with the other.
        let mut renewed = false;
        for _ in 0..1500 {
            if let Some(now) = interface.dhcpv6_lease()
                && let Some((again, until)) = now.address
                && again == address
                && until > expires
            {
                renewed = true;
                break;
            }
            hermes::thread::sleep(100);
        }
        assert!(renewed, "never renewed");
        let mut text = Text {
            bytes: [0; 160],
            length: 0,
        };
        let _ = write!(text, "renewed {address}");
        let answer = tell(&socket, &text.bytes[..text.length], 60);
        assert_eq!(&answer[..4], b"done");
        hermes::println!("HERMES-DHCPV6-DONE");
    }
}

hermes::ktest_main!("net_dhcpv6");
