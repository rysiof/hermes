//! An mDNS responder, after Zephyr's `MDNS_RESPONDER`, with DNS-SD's services (`DNS_SD`): a thread on UDP port
//! 5353 of both versions of IP, in mDNS's groups, answering for `<name>.local` and the services it's given,
//! by `kcore::net::mdns`, which decides everything. It says who it is twice when it starts, as RFC 6762 §8.3
//! has it, and then answers what it's asked: to the group, or to whoever asked, if they asked that way or
//! are a resolver of the unicast kind.
//!
//! ```ignore
//! static SERVICES: [Service; 1] = [Service { instance: "bench", kind: "_http._tcp", port: 80, txt: &[] }];
//! hermes::net::mdns::start_responder(interface, "hermes", &SERVICES)?;
//! ```

use super::socket::{SocketError, UdpSocket};
use super::{Interface, READABLE};
use crate::poll::poll;
use crate::sync::Locked;
use crate::time::Timeout;
use core::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
#[cfg(CONFIG_DNS_SD)]
pub use hermes_kcore::net::mdns::Service;
use hermes_kcore::net::mdns::{self, Host};

/// How many of its IPv6 addresses are answered with.
const ADDRESSES: usize = 4;
/// RFC 6762 §8.3: at least twice, a second apart.
const ANNOUNCEMENTS: u32 = 2;
const ANNOUNCE_INTERVAL_MS: u64 = 1000;

#[derive(Clone, Copy)]
struct Config {
    interface: Interface,
    name: &'static str,
    #[cfg(CONFIG_DNS_SD)]
    services: &'static [Service<'static>],
}

static CONFIG: Locked<Option<Config>> = Locked::new(None);

/// Why the responder couldn't start.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ResponderError {
    /// A name that isn't one DNS label, or a service's that isn't.
    BadName,
    /// It's running already.
    Running,
}

/// Starts answering for `<name>.local` on an interface, and with `DNS_SD` for `services`: their types,
/// instances, ports and TXT.
pub fn start_responder(
    interface: Interface,
    name: &'static str,
    #[cfg(CONFIG_DNS_SD)] services: &'static [Service<'static>],
) -> Result<(), ResponderError> {
    let label = |text: &str| !text.is_empty() && text.len() <= 63;
    if !label(name) || name.contains('.') {
        return Err(ResponderError::BadName);
    }
    #[cfg(CONFIG_DNS_SD)]
    if !services
        .iter()
        .all(|s| label(s.instance) && s.kind.split('.').all(label))
    {
        return Err(ResponderError::BadName);
    }
    let mut config = CONFIG.lock(Timeout::Forever).map_err(|_| ResponderError::Running)?;
    if config.is_some() {
        return Err(ResponderError::Running);
    }
    *config = Some(Config {
        interface,
        name,
        #[cfg(CONFIG_DNS_SD)]
        services,
    });
    drop(config);
    RESPONDER.start();
    Ok(())
}

crate::thread!(RESPONDER, stack = 8192, priority = 12, responder);

/// A socket on port 5353 of one version of IP, in its group, sending to it with the TTL mDNS wants.
fn open(interface: Interface, group: IpAddr) -> Result<UdpSocket, SocketError> {
    let any = match group {
        IpAddr::V4(_) => IpAddr::V4(Ipv4Addr::UNSPECIFIED),
        IpAddr::V6(_) => IpAddr::V6(Ipv6Addr::UNSPECIFIED),
    };
    let socket = UdpSocket::bind(SocketAddr::new(any, mdns::PORT))?;
    socket.join_multicast(interface, group)?;
    socket.set_multicast_ttl(mdns::MULTICAST_TTL)?;
    Ok(socket)
}

/// What this host is now: its addresses can have changed since it started.
fn with_host<T>(config: &Config, action: impl FnOnce(&Host<'_>) -> T) -> T {
    let mut v6 = [Ipv6Addr::UNSPECIFIED; ADDRESSES];
    let count = config.interface.ipv6_addresses(&mut v6);
    let host = Host {
        name: config.name,
        ipv4: config.interface.ipv4().map(|ipv4| ipv4.address),
        ipv6: &v6[..count],
        #[cfg(CONFIG_DNS_SD)]
        services: config.services,
        #[cfg(not(CONFIG_DNS_SD))]
        services: &[],
    };
    action(&host)
}

fn responder() {
    let Some(config) = CONFIG.lock(Timeout::Forever).ok().and_then(|config| *config) else {
        return;
    };
    let sockets = [
        (
            cfg!(CONFIG_NET_IPV4)
                .then(|| open(config.interface, IpAddr::V4(mdns::GROUP_V4)).ok())
                .flatten(),
            IpAddr::V4(mdns::GROUP_V4),
        ),
        (
            cfg!(CONFIG_NET_IPV6)
                .then(|| open(config.interface, IpAddr::V6(mdns::GROUP_V6)).ok())
                .flatten(),
            IpAddr::V6(mdns::GROUP_V6),
        ),
    ];
    let mut message = [0; mdns::MAX_MESSAGE];
    let mut out = [0; mdns::MAX_MESSAGE];
    for round in 0..ANNOUNCEMENTS {
        if round > 0 {
            crate::thread::sleep(ANNOUNCE_INTERVAL_MS);
        }
        if let Some(length) = with_host(&config, |host| mdns::announce(host, &mut out)) {
            for (socket, group) in &sockets {
                if let Some(socket) = socket {
                    // Lost is lost: the next query has it answered anyway.
                    let _ = socket.send_to(&out[..length], SocketAddr::new(*group, mdns::PORT), Timeout::NoWait);
                }
            }
        }
    }
    loop {
        let waited = match (&sockets[0].0, &sockets[1].0) {
            (Some(v4), Some(v6)) => poll(
                &mut [v4.poll_event(READABLE), v6.poll_event(READABLE)],
                Timeout::Forever,
            ),
            (Some(one), None) | (None, Some(one)) => poll(&mut [one.poll_event(READABLE)], Timeout::Forever),
            (None, None) => return,
        };
        if waited.is_err() {
            crate::thread::sleep(10);
        }
        for (socket, group) in &sockets {
            let Some(socket) = socket else {
                continue;
            };
            while let Ok((count, from)) = socket.recv_from(&mut message, Timeout::NoWait) {
                let reply = with_host(&config, |host| {
                    mdns::respond(&message[..count], from.port(), host, &mut out)
                });
                if let Some(reply) = reply {
                    let to = if reply.unicast {
                        from
                    } else {
                        SocketAddr::new(*group, mdns::PORT)
                    };
                    let _ = socket.send_to(&out[..reply.length], to, Timeout::from_millis(100));
                }
            }
        }
    }
}
