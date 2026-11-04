//! An OPC UA server on TCP, after the Micro Embedded Device Server profile: `kcore::opcua` decides everything,
//! and this holds it, takes connections, and gives it the time.
//!
//! ```ignore
//! hermes::opcua::init(config, |space| { space.add_variable(...); });
//! OPCUA_THREAD.start();                    // a thread that calls hermes::opcua::serve(4840)
//! hermes::opcua::with_space(|space, now| space.set(temperature, Stored::Double(21.5), now));
//! ```
//!
//! One connection at a time, and one session on it: a second client waits for the first to go. Times are
//! [`crate::ptp_clock`]'s with `CONFIG_PTP_CLOCK`, and otherwise time since boot from 1970, as the image knows
//! no date.

use crate::net::SocketError;
use crate::net::socket::{TcpListener, TcpStream};
use crate::sync::Locked;
use crate::time::Timeout;
use core::net::{IpAddr, Ipv4Addr, SocketAddr};
pub use hermes_kcore::opcua::binary::{DateTime, NodeId, UNIX_EPOCH, Value};
pub use hermes_kcore::opcua::ids;
use hermes_kcore::opcua::server::{BUFFER, Outcome, Server};
pub use hermes_kcore::opcua::server::{Config, Event};
pub use hermes_kcore::opcua::space::{AddressSpace, Handle, Key, SpaceError, Stored, Text};
pub use hermes_kcore::opcua::status;

/// How many nodes the address space has room for, the standard ones included.
pub const NODES: usize = hermes_config::OPCUA_MAX_NODES as usize;

pub type Space = AddressSpace<NODES>;

/// Nothing's said of a server until [`init`].
const UNSET: Config = Config {
    endpoint_url: "",
    application_name: "",
    product_uri: "",
    manufacturer: "",
    software_version: "",
};

struct Shared {
    /// Made in place, as its address space is kilobytes: a stack needn't hold it.
    server: Server<NODES>,
    ready: bool,
    rx: [u8; BUFFER],
    tx: [u8; BUFFER],
}

static SHARED: Locked<Shared> = Locked::new(Shared {
    server: Server::idle(UNSET),
    ready: false,
    rx: [0; BUFFER],
    tx: [0; BUFFER],
});

fn lock() -> crate::sync::LockedGuard<Shared> {
    match SHARED.lock(Timeout::Forever) {
        Ok(guard) => guard,
        Err(error) => panic!("OPC UA's lock: {error:?}"),
    }
}

/// The time, as OPC UA counts it.
pub fn now() -> DateTime {
    #[cfg(CONFIG_PTP_CLOCK)]
    let since_1970 = crate::ptp_clock::now().max(0) / 100;
    #[cfg(not(CONFIG_PTP_CLOCK))]
    let since_1970 = (crate::time::cycles_to_nanos(crate::time::cycles()) / 100) as i64;
    UNIX_EPOCH + since_1970
}

/// Sets up the server, with namespace 1 named `namespace_uri`, and whatever `build` adds to it.
pub fn init(
    config: Config,
    namespace_uri: &'static str,
    application_uri: &'static str,
    build: impl FnOnce(&mut Space),
) {
    let mut seed = [0; 8];
    crate::random::fill(&mut seed);
    let mut shared = lock();
    shared.server.space.reset(namespace_uri, application_uri);
    build(&mut shared.server.space);
    shared.server.set_config(config);
    shared.server.start(now(), u64::from_le_bytes(seed));
    shared.ready = true;
}

/// Runs something on the address space, with the time, as the application does to set or look at values.
pub fn with_space<T>(action: impl FnOnce(&mut Space, DateTime) -> T) -> T {
    let mut shared = lock();
    assert!(shared.ready, "hermes::opcua::init first");
    action(&mut shared.server.space, now())
}

/// The oldest thing a client's done that hasn't been asked for.
pub fn take_event() -> Option<Event> {
    lock().server.take_event()
}

/// Whether a client has a session that's been activated, and the subscriptions and items it has.
pub fn clients() -> (bool, usize, usize) {
    let shared = lock();
    let (subscriptions, items) = shared.server.subscription_count();
    (shared.server.has_session(), subscriptions, items)
}

/// Why a connection ended.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Ended {
    /// The client closed it, or the server did, as the protocol said to.
    Closed,
    Socket(SocketError),
}

/// Accepts connections on `port`, one at a time, for as long as `more` says to go on, which it's asked after
/// each.
pub fn serve(port: u16, mut more: impl FnMut(Ended) -> bool) -> Result<(), SocketError> {
    let listener = TcpListener::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), port), 1)?;
    loop {
        let (mut stream, _) = listener.accept(Timeout::Forever)?;
        let ended = connection(&mut stream);
        lock().server.disconnected();
        let _ = stream.shutdown();
        if !more(ended) {
            return Ok(());
        }
    }
}

/// How long to wait for the next message before looking at subscriptions anyway.
const MOST_WAIT_MS: u64 = 100;

fn connection(stream: &mut TcpStream) -> Ended {
    let _ = stream.set_nodelay(true);
    loop {
        // Until a message starts, or a subscription is due.
        let wait_ms = {
            let shared = lock();
            let due = shared.server.next_due();
            due.map_or(MOST_WAIT_MS, |due| ((due - now()).max(0) / 10_000) as u64)
                .clamp(1, MOST_WAIT_MS)
        };
        let mut header = [0; 8];
        match stream.read(&mut header[..1], Timeout::from_millis(wait_ms)) {
            Ok(0) => return Ended::Closed,
            Ok(_) => {}
            Err(SocketError::TimedOut | SocketError::WouldBlock) => {
                if let Err(error) = publish(stream) {
                    return Ended::Socket(error);
                }
                continue;
            }
            Err(error) => return Ended::Socket(error),
        }
        let wait = Timeout::from_millis(10_000);
        match stream.read_full(&mut header[1..], wait) {
            Ok(7) => {}
            Ok(_) => return Ended::Closed,
            Err(error) => return Ended::Socket(error),
        }
        let length = u32::from_le_bytes([header[4], header[5], header[6], header[7]]) as usize;
        let mut guard = lock();
        let Shared { server, rx, tx, .. } = &mut *guard;
        let outcome = if (8..=BUFFER).contains(&length) {
            rx[..8].copy_from_slice(&header);
            match stream.read_full(&mut rx[8..length], wait) {
                Ok(n) if n == length - 8 => server.receive(now(), &rx[..length], tx),
                Ok(_) => return Ended::Closed,
                Err(error) => return Ended::Socket(error),
            }
        } else {
            // Too long to read, so the header's all it gets to see, which it refuses.
            server.receive(now(), &header, tx)
        };
        match outcome {
            Outcome::Reply(n) => {
                if let Err(error) = stream.write_all(&tx[..n], wait) {
                    return Ended::Socket(error);
                }
            }
            Outcome::Close(n) => {
                let _ = stream.write_all(&tx[..n], wait);
                return Ended::Closed;
            }
            Outcome::Nothing => {}
        }
        drop(guard);
        if let Err(error) = publish(stream) {
            return Ended::Socket(error);
        }
    }
}

/// Sends whatever Publish answers are due.
fn publish(stream: &mut TcpStream) -> Result<(), SocketError> {
    loop {
        let mut guard = lock();
        let Shared { server, tx, .. } = &mut *guard;
        let Some(n) = server.poll(now(), tx) else { return Ok(()) };
        stream.write_all(&tx[..n], Timeout::from_millis(10_000))?;
    }
}
