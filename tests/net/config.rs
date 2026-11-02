//! What each option does to what's there, for `ci/config_matrix.sh` to run with each of them off. What's in
//! here is what's still meant to work, so that with anything off the rest is seen to have been left alone, and
//! what's off has to say so or not exist.
#![no_std]
#![no_main]

use core::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
#[cfg(CONFIG_NET_SOCKETS)]
use hermes::net::socket::SocketError;
use hermes::time::Timeout;

const LONG: Timeout = Timeout::from_millis(60_000);
const V4: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);
const V6: IpAddr = IpAddr::V6(Ipv6Addr::LOCALHOST);
#[allow(unused)]
const ADDRESSES: [IpAddr; 2] = [V4, V6];

fn expected_ping(address: IpAddr) -> Result<(), hermes::net::SocketError> {
    let version_is_on = if address.is_ipv4() {
        cfg!(CONFIG_NET_IPV4)
    } else {
        cfg!(CONFIG_NET_IPV6)
    };
    if !version_is_on {
        Err(hermes::net::SocketError::Unsupported)
    } else if !cfg!(CONFIG_NET_LOOPBACK) {
        Err(hermes::net::SocketError::TimedOut)
    } else {
        Ok(())
    }
}

hermes::ktest! {
    fn a_ping_does_as_the_configuration_says() {
        for address in ADDRESSES {
            let got = hermes::net::ping(address, 16, Timeout::from_millis(300)).map(|_| ());
            assert_eq!(got, expected_ping(address), "{address}");
        }
    }
}

#[cfg(all(CONFIG_NET_SOCKETS, CONFIG_NET_UDP))]
hermes::ktest! {
    fn udp_does_as_the_configuration_says() {
        use hermes::net::socket::UdpSocket;
        for address in ADDRESSES {
            let on = if address.is_ipv4() { cfg!(CONFIG_NET_IPV4) } else { cfg!(CONFIG_NET_IPV6) };
            let bound = UdpSocket::bind(SocketAddr::new(address, 6000));
            if !on {
                assert_eq!(bound.err(), Some(SocketError::Unsupported));
                continue;
            }
            let receiver = bound.unwrap();
            if !cfg!(CONFIG_NET_LOOPBACK) {
                continue;
            }
            let sender = UdpSocket::bind(SocketAddr::new(address, 6001)).unwrap();
            sender.send_to(b"hello", SocketAddr::new(address, 6000), LONG).unwrap();
            let mut out = [0; 8];
            let (count, _) = receiver.recv_from(&mut out, LONG).unwrap();
            assert_eq!(&out[..count], b"hello");
        }
    }
}

#[cfg(all(CONFIG_NET_SOCKETS, CONFIG_NET_TCP))]
hermes::ktest! {
    fn tcp_does_as_the_configuration_says() {
        use hermes::net::socket::{TcpListener, TcpStream};
        for address in ADDRESSES {
            let on = if address.is_ipv4() { cfg!(CONFIG_NET_IPV4) } else { cfg!(CONFIG_NET_IPV6) };
            let listener = TcpListener::bind(SocketAddr::new(address, 6002), 1);
            if !on {
                assert_eq!(listener.err(), Some(SocketError::Unsupported));
                continue;
            }
            let listener = listener.unwrap();
            let remote = SocketAddr::new(address, 6002);
            if !cfg!(CONFIG_NET_LOOPBACK) {
                assert_eq!(TcpStream::connect(remote, LONG).err(), Some(SocketError::NoRoute));
                continue;
            }
            let mut client = TcpStream::connect(remote, LONG).unwrap();
            let (mut server, _) = listener.accept(LONG).unwrap();
            client.write_all(b"hello", LONG).unwrap();
            let mut out = [0; 8];
            assert_eq!(server.read_full(&mut out[..5], LONG), Ok(5));
            assert_eq!(&out[..5], b"hello");
        }
    }
}

// Fragments only have somewhere to go on loopback.
#[cfg(all(CONFIG_NET_SOCKETS, CONFIG_NET_UDP, CONFIG_NET_LOOPBACK))]
hermes::ktest! {
    fn a_long_datagram_gets_through_only_with_fragments_on() {
        use hermes::net::socket::UdpSocket;
        for (address, on) in [
            (V4, cfg!(CONFIG_NET_IPV4) && cfg!(CONFIG_NET_IPV4_FRAGMENT)),
            (V6, cfg!(CONFIG_NET_IPV6) && cfg!(CONFIG_NET_IPV6_FRAGMENT)),
        ] {
            let version_is_on = if address.is_ipv4() { cfg!(CONFIG_NET_IPV4) } else { cfg!(CONFIG_NET_IPV6) };
            if !version_is_on {
                continue;
            }
            let receiver = UdpSocket::bind(SocketAddr::new(address, 6003)).unwrap();
            let sender = UdpSocket::bind(SocketAddr::new(address, 6004)).unwrap();
            let data = [0x77; 3000];
            sender.send_to(&data, SocketAddr::new(address, 6003), LONG).unwrap();
            let mut out = [0; 3100];
            let got = receiver.recv_from(&mut out, Timeout::from_millis(300));
            if on {
                let (count, _) = got.unwrap();
                assert_eq!(out[..count], data);
            } else {
                assert_eq!(got.err(), Some(SocketError::TimedOut), "{address}");
            }
        }
    }
}

hermes::ktest_main!("net_config");
