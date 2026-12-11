//! Sends each message to a syslog server, as an RFC 5424 message in a UDP datagram of its own, as Zephyr's
//! `LOG_BACKEND_NET` does: `hermes_kcore::log::syslog` has the format.
//!
//! The server is `CONFIG_LOG_BACKEND_NET_SERVER`, `192.0.2.1:514`, `[2001:db8::1]:514` or an address alone for
//! port 514, or what [`set_server`] says, as Zephyr's `log_backend_net_set_addr`. Until there's one, and while
//! the network can't take a message, messages are lost and counted: a logger isn't why anything else fails.
//! A message is handed to the socket without waiting, as Zephyr's is with `ZSOCK_MSG_DONTWAIT`: one the socket has
//! no room for there and then is dropped and counted, so a link that's down, or a neighbour that never answers,
//! costs messages and not the log thread's time, and the console's backend behind it goes on as before. It still
//! takes the network's lock, so it runs on the log thread alone, which is why it needs deferred mode, and never in
//! a panic. TCP, structured data, and a host name from DHCP are *absent*.

use super::backend::Backend;
use super::{KCell, KernelGuard};
use crate::net::socket::UdpSocket;
use crate::time::Timeout;
use core::cell::UnsafeCell;
use core::net::{IpAddr, Ipv4Addr, SocketAddr};
use core::str::FromStr;
use core::sync::atomic::{AtomicU32, Ordering};
#[cfg(not(target_has_atomic = "ptr"))]
use hermes_arch_api::atomic::*;
use hermes_kcore::log::text::FixedText;

/// `CONFIG_LOG_BACKEND_NET_MAX_BUF_SIZE`: a message longer than this is cut short.
const BUFFER: usize = hermes_config::LOG_BACKEND_NET_MAX_BUF_SIZE as usize;
const _: () = assert!(BUFFER >= 64);
/// Syslog's port, for an address without one.
pub const PORT: u16 = 514;
/// RFC 5424's HOSTNAME, `CONFIG_LOG_BACKEND_NET_HOSTNAME`.
const HOSTNAME: &str = hermes_config::LOG_BACKEND_NET_HOSTNAME;

static LOST: AtomicU32 = AtomicU32::new(0);
static SENT: AtomicU32 = AtomicU32::new(0);
static SERVER: KCell<Option<SocketAddr>> = KCell::new(None);

/// An address as `CONFIG_LOG_BACKEND_NET_SERVER` has it, with or without a port.
pub fn parse_server(text: &str) -> Option<SocketAddr> {
    if let Ok(address) = SocketAddr::from_str(text) {
        return Some(address);
    }
    let bare = text.strip_prefix('[').and_then(|t| t.strip_suffix(']')).unwrap_or(text);
    IpAddr::from_str(bare).ok().map(|ip| SocketAddr::new(ip, PORT))
}

/// Where messages go from now on, rather than `CONFIG_LOG_BACKEND_NET_SERVER`.
pub fn set_server(server: SocketAddr) {
    let mut guard = KernelGuard::lock();
    *SERVER.get(&mut guard.token) = Some(server);
}

fn server() -> Option<SocketAddr> {
    let mut guard = KernelGuard::lock();
    let server = SERVER.get(&mut guard.token);
    if server.is_none() {
        *server = parse_server(hermes_config::LOG_BACKEND_NET_SERVER);
    }
    *server
}

/// How many messages couldn't be sent, for having nowhere to go or the network refusing them.
pub fn lost() -> u32 {
    LOST.load(Ordering::Relaxed)
}

/// How many have been handed to the network, which may yet drop them, as UDP may.
pub fn sent() -> u32 {
    SENT.load(Ordering::Relaxed)
}

pub(super) struct NetBackend {
    socket: UnsafeCell<Option<UdpSocket>>,
}

// SAFETY: only the log thread writes to backends that aren't safe when masked, one message at a time: deferred
// mode is required.
unsafe impl Sync for NetBackend {}

pub(super) static NET: NetBackend = NetBackend {
    socket: UnsafeCell::new(None),
};

impl Backend for NetBackend {
    fn safe_when_masked(&self) -> bool {
        false
    }

    fn write(&self, record: &[u8]) {
        let Some(to) = server() else {
            LOST.fetch_add(1, Ordering::Relaxed);
            return;
        };
        let Ok(decoded) = super::decode(record) else {
            LOST.fetch_add(1, Ordering::Relaxed);
            return;
        };
        let mut message = FixedText::<BUFFER>::new();
        let _ = hermes_kcore::log::syslog::write_message(&decoded, super::TICK_HZ, HOSTNAME, &mut message);
        // SAFETY: see the Sync impl.
        let slot = unsafe { &mut *self.socket.get() };
        if slot.is_none() {
            let any = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0);
            *slot = UdpSocket::bind(any).ok();
        }
        let sent = slot
            .as_ref()
            .is_some_and(|socket| socket.send_to(message.as_bytes(), to, Timeout::NoWait).is_ok());
        if sent {
            SENT.fetch_add(1, Ordering::Relaxed);
        } else {
            LOST.fetch_add(1, Ordering::Relaxed);
        }
    }
}
