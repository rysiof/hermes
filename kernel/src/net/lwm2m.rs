//! An LwM2M 1.1 client on a UDP socket, after Zephyr's `lwm2m_engine`: `hermes_kcore::lwm2m::client` does
//! everything but wait, which [`Client::step`] does, in the caller's thread, so the application decides when
//! readings change and what an Execute of Reboot means.
//!
//! ```ignore
//! let mut client = Client::new(server, "hermes-node", objects)?;
//! client.start()?;
//! loop {
//!     match client.step(Timeout::from_millis(1000))? {
//!         Some(Event::Executed(path)) if path == REBOOT => break,
//!         _ => client.set_temperature(read_sensor()),
//!     }
//! }
//! client.deregister(Timeout::from_millis(10_000))?;
//! ```

use super::Deadline;
use super::socket::{SocketError, UdpSocket};
use crate::time::{self, Timeout};
use core::net::{IpAddr, Ipv4Addr, SocketAddr};
use hermes_kcore::lwm2m::client;
pub use hermes_kcore::lwm2m::client::{BUFFER, Event, State};
pub use hermes_kcore::lwm2m::objects::{Device, Objects, Temperature};
pub use hermes_kcore::lwm2m::{Path, Value};

/// The Device object's Reboot, which the server executes and the application carries out.
pub const REBOOT: Path = Path::resource(3, 0, 4);

/// One client of one server.
pub struct Client {
    socket: UdpSocket,
    server: SocketAddr,
    inner: client::Client<'static>,
}

fn send(socket: &UdpSocket, server: SocketAddr) -> impl FnMut(&[u8]) + '_ {
    move |message: &[u8]| {
        // A datagram that can't go is as good as lost on the way, which CoAP's retransmission is for.
        let _ = socket.send_to(message, server, Timeout::from_millis(1000));
    }
}

impl Client {
    /// A client of `server`, by the name `endpoint`, with these objects, on a port of its own.
    pub fn new(server: SocketAddr, endpoint: &'static str, objects: Objects) -> Result<Self, SocketError> {
        let socket = UdpSocket::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0))?;
        let mut seed = [0; 4];
        crate::random::fill(&mut seed);
        Ok(Self {
            socket,
            server,
            inner: client::Client::new(endpoint, objects, u32::from_le_bytes(seed)),
        })
    }

    pub fn state(&self) -> State {
        self.inner.state()
    }

    pub fn objects(&self) -> &Objects {
        &self.inner.objects
    }

    /// The objects, to change; say what changed with [`Self::changed`] for observers to hear.
    pub fn objects_mut(&mut self) -> &mut Objects {
        &mut self.inner.objects
    }

    pub fn changed(&mut self, path: &Path) {
        self.inner.changed(path);
    }

    /// A new reading for IPSO's Temperature, which observers of it then hear.
    #[cfg(CONFIG_LWM2M_IPSO_TEMP_SENSOR)]
    pub fn set_temperature(&mut self, celsius: f64) {
        if let Some(t) = self.inner.objects.temperature.as_mut() {
            t.measured(celsius);
        }
        self.inner.changed(&Path::resource(3303, 0, 5700));
    }

    /// Registers.
    pub fn start(&mut self) {
        let now = time::uptime_millis();
        self.inner.start(now, &mut send(&self.socket, self.server));
    }

    /// Waits up to `timeout` for the server or for something that's due, and does it. Says what happened,
    /// if anything did that the application might want to know.
    pub fn step(&mut self, timeout: Timeout) -> Result<Option<Event>, SocketError> {
        let deadline = Deadline::new(timeout);
        loop {
            let now = time::uptime_millis();
            if let Some(event) = self.inner.poll(now, &mut send(&self.socket, self.server)) {
                return Ok(Some(event));
            }
            let due = self
                .inner
                .next_deadline()
                .map(|at| Timeout::from_millis(at.saturating_sub(now).max(1)));
            let wait = match (due, deadline.remaining()) {
                (Some(due), Timeout::Forever) => due,
                (Some(Timeout::Ticks(a)), Timeout::Ticks(b)) => Timeout::Ticks(a.min(b)),
                (_, remaining) => remaining,
            };
            let mut datagram = [0; BUFFER];
            match self.socket.recv_from(&mut datagram, wait) {
                Ok((length, from)) => {
                    if from != self.server {
                        continue;
                    }
                    let now = time::uptime_millis();
                    let event = self
                        .inner
                        .input(&datagram[..length], now, &mut send(&self.socket, self.server));
                    if event.is_some() {
                        return Ok(event);
                    }
                }
                Err(SocketError::TimedOut | SocketError::WouldBlock) => {}
                Err(error) => return Err(error),
            }
            if deadline.passed() {
                return Ok(None);
            }
        }
    }

    /// De-registers, and waits for the server to say so, or for CoAP to give up asking.
    pub fn deregister(&mut self, timeout: Timeout) -> Result<(), SocketError> {
        let now = time::uptime_millis();
        self.inner.deregister(now, &mut send(&self.socket, self.server));
        let deadline = Deadline::new(timeout);
        while self.inner.state() == State::Deregistering {
            if deadline.passed() {
                return Err(SocketError::TimedOut);
            }
            self.step(deadline.remaining())?;
        }
        Ok(())
    }
}
