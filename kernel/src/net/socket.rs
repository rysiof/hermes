//! Sockets, after Zephyr's `net/lib/sockets` and shaped like `std::net`: owned values, with `Timeout`s where
//! std blocks. Dropping one closes it.
//!
//! There's no `socket()` and no file descriptors. Each kind of socket is its own type, so a listener can't be
//! read from, nor a datagram socket connected to a stream, and what's off in Kconfig doesn't exist at all.
//!
//! **Readiness.** Each socket has a [`Event`] that always says what could be done with it: [`READABLE`],
//! [`WRITABLE`] and [`FAILED`]. That's what a blocking call here waits on, and with `CONFIG_POLL` it's what
//! [`crate::poll`] can wait on along with other things, with `poll_event`.
//!
//! [`READABLE`]: super::READABLE
//! [`WRITABLE`]: super::WRITABLE
//! [`FAILED`]: super::FAILED

#[cfg(CONFIG_NET_TCP)]
use super::now_ms;
use super::{Deadline, EVENTS, FAILED, READABLE, WRITABLE, lock, start, with_stack};
#[cfg(CONFIG_POLL)]
use crate::poll::PollEvent;
use crate::sync::{Event, EventMode};
use crate::time::Timeout;
#[cfg(CONFIG_NET_UDP)]
use core::net::IpAddr;
use core::net::SocketAddr;
pub use hermes_kcore::net::stack::SocketError;
#[cfg(CONFIG_NET_TCP)]
use hermes_kcore::net::stack::TcpHandle;
#[cfg(CONFIG_NET_UDP)]
use hermes_kcore::net::stack::UdpHandle;
#[cfg(CONFIG_NET_TCP)]
pub use hermes_kcore::net::tcp::State as TcpState;

/// Waits for an event to have these bits. Says if time ran out, for those it's for to work out what that means.
fn wait(event: &'static Event, mask: u32, deadline: Deadline) -> Result<(), SocketError> {
    event
        .wait(mask, EventMode::Any, false, deadline.remaining())
        .map(|_| ())
        .map_err(|_| SocketError::TimedOut)
}

/// What a socket with no timeout wants to know: is there anything now?
fn would_block_to_timeout(error: SocketError, timeout: Timeout) -> SocketError {
    match (error, timeout) {
        (SocketError::WouldBlock, Timeout::NoWait) => SocketError::WouldBlock,
        (SocketError::WouldBlock, _) => SocketError::TimedOut,
        (other, _) => other,
    }
}

#[cfg(CONFIG_NET_TCP)]
fn tcp_event(handle: TcpHandle) -> &'static Event {
    &EVENTS[handle.0]
}

/// A TCP connection.
#[cfg(CONFIG_NET_TCP)]
pub struct TcpStream {
    handle: TcpHandle,
}

#[cfg(CONFIG_NET_TCP)]
impl TcpStream {
    /// Starts connecting to `remote` and comes back at once, with the stream still connecting: its event says
    /// [`WRITABLE`] once it's connected and [`FAILED`] if it can't be, which [`TcpStream::error`] then says why.
    /// What a nonblocking `connect` in C is.
    ///
    /// [`WRITABLE`]: super::WRITABLE
    /// [`FAILED`]: super::FAILED
    pub fn connect_nonblocking(remote: SocketAddr) -> Result<Self, SocketError> {
        start();
        let handle = with_stack(|stack| {
            let handle = stack.tcp_open()?;
            if let Err(error) = stack.tcp_connect(handle, remote) {
                let _ = stack.tcp_close(handle, now_ms());
                return Err(error);
            }
            Ok(handle)
        })?;
        Ok(Self { handle })
    }

    /// Why it failed, if it has: what `SO_ERROR` says.
    pub fn error(&self) -> Option<SocketError> {
        lock().stack.tcp_error(self.handle).map(SocketError::from)
    }

    /// Whether it's still connecting, as [`TcpStream::connect_nonblocking`] leaves it.
    pub fn is_connecting(&self) -> bool {
        matches!(
            lock().stack.tcp_state(self.handle),
            Some(TcpState::SynSent | TcpState::SynReceived)
        )
    }

    /// Connects to `remote`, from whichever address and port suit, and waits for that to be done.
    pub fn connect(remote: SocketAddr, timeout: Timeout) -> Result<Self, SocketError> {
        start();
        let handle = with_stack(|stack| {
            let handle = stack.tcp_open()?;
            if let Err(error) = stack.tcp_connect(handle, remote) {
                let _ = stack.tcp_close(handle, now_ms());
                return Err(error);
            }
            Ok(handle)
        })?;
        let stream = Self { handle };
        let deadline = Deadline::new(timeout);
        loop {
            {
                let guard = lock();
                if let Some(error) = guard.stack.tcp_error(handle) {
                    return Err(error.into());
                }
                match guard.stack.tcp_state(handle) {
                    Some(TcpState::SynSent | TcpState::SynReceived) => {}
                    Some(TcpState::Closed) | None => return Err(SocketError::NotConnected),
                    Some(_) => return Ok(stream),
                }
            }
            if wait(tcp_event(handle), WRITABLE | FAILED, deadline).is_err() {
                // Dropping it stops it trying.
                return Err(SocketError::TimedOut);
            }
        }
    }

    /// Reads what's there, up to the size of the buffer, waiting for something if there's nothing. `Ok(0)`
    /// is the far end having finished, unless the buffer's empty. Runs out of time as `TimedOut`, or as
    /// `WouldBlock` for a timeout of `NoWait`.
    pub fn read(&mut self, out: &mut [u8], timeout: Timeout) -> Result<usize, SocketError> {
        let deadline = Deadline::new(timeout);
        loop {
            match with_stack(|stack| stack.tcp_recv(self.handle, out)) {
                Err(SocketError::WouldBlock) => {
                    if deadline.passed() {
                        return Err(would_block_to_timeout(SocketError::WouldBlock, timeout));
                    }
                }
                other => return other,
            }
            if wait(tcp_event(self.handle), READABLE | FAILED, deadline).is_err() {
                return Err(would_block_to_timeout(SocketError::WouldBlock, timeout));
            }
        }
    }

    /// Reads until the buffer's full, or says how much it got if the stream ended first.
    pub fn read_full(&mut self, out: &mut [u8], timeout: Timeout) -> Result<usize, SocketError> {
        let deadline = Deadline::new(timeout);
        let mut count = 0;
        while count < out.len() {
            let got = self.read(&mut out[count..], deadline.remaining())?;
            if got == 0 {
                break;
            }
            count += got;
        }
        Ok(count)
    }

    /// Writes what there's room for, waiting for room if there's none, and says how much that was.
    pub fn write(&mut self, data: &[u8], timeout: Timeout) -> Result<usize, SocketError> {
        let deadline = Deadline::new(timeout);
        loop {
            match with_stack(|stack| stack.tcp_send(self.handle, data)) {
                Err(SocketError::WouldBlock) => {
                    if deadline.passed() {
                        return Err(would_block_to_timeout(SocketError::WouldBlock, timeout));
                    }
                }
                other => return other,
            }
            if wait(tcp_event(self.handle), WRITABLE | FAILED, deadline).is_err() {
                return Err(would_block_to_timeout(SocketError::WouldBlock, timeout));
            }
        }
    }

    /// Writes all of it, or says why it can't. With an error, some of it may still have gone.
    pub fn write_all(&mut self, mut data: &[u8], timeout: Timeout) -> Result<(), SocketError> {
        let deadline = Deadline::new(timeout);
        while !data.is_empty() {
            let count = self.write(data, deadline.remaining())?;
            data = &data[count..];
        }
        Ok(())
    }

    /// Says this end has finished sending. It can still read.
    pub fn shutdown(&mut self) -> Result<(), SocketError> {
        with_stack(|stack| stack.tcp_shutdown(self.handle))
    }

    /// Whether to send small writes at once, rather than wait for what's in flight, which is Nagle's rule.
    pub fn set_nodelay(&mut self, nodelay: bool) -> Result<(), SocketError> {
        with_stack(|stack| stack.tcp_set_nodelay(self.handle, nodelay))
    }

    /// Ends it now with a reset, for when the far end shouldn't take it for having finished properly.
    pub fn abort(self) {
        let handle = self.handle;
        core::mem::forget(self);
        with_stack(|stack| {
            let _ = stack.tcp_abort(handle, now_ms());
        });
    }

    pub fn state(&self) -> Option<TcpState> {
        lock().stack.tcp_state(self.handle)
    }

    pub fn peer_addr(&self) -> Option<SocketAddr> {
        lock().stack.tcp_remote(self.handle)
    }

    /// The address and port it's using, once it's connected.
    pub fn local_addr(&self) -> Option<SocketAddr> {
        let (ip, port) = lock().stack.tcp_local(self.handle)?;
        Some(SocketAddr::new(ip?, port))
    }

    /// Its readiness, for waiting on.
    pub fn event(&self) -> &'static Event {
        tcp_event(self.handle)
    }

    /// For `hermes::poll`, for any of the bits in `mask`.
    #[cfg(CONFIG_POLL)]
    pub fn poll_event(&self, mask: u32) -> PollEvent {
        PollEvent::event(self.event(), mask, EventMode::Any)
    }
}

#[cfg(CONFIG_NET_TCP)]
impl Drop for TcpStream {
    fn drop(&mut self) {
        let handle = self.handle;
        with_stack(|stack| {
            let _ = stack.tcp_close(handle, now_ms());
        });
    }
}

/// A TCP socket waiting for connections.
#[cfg(CONFIG_NET_TCP)]
pub struct TcpListener {
    handle: TcpHandle,
}

#[cfg(CONFIG_NET_TCP)]
impl TcpListener {
    /// Starts listening at `local`, with at most `backlog` connections waiting to be accepted. Each of those
    /// takes a socket from `CONFIG_NET_MAX_CONTEXTS` for as long as it's there. Port 0 picks one.
    pub fn bind(local: SocketAddr, backlog: usize) -> Result<Self, SocketError> {
        start();
        let handle = with_stack(|stack| {
            let handle = stack.tcp_open()?;
            let result = stack
                .tcp_bind(handle, local)
                .and_then(|()| stack.tcp_listen(handle, backlog));
            if let Err(error) = result {
                let _ = stack.tcp_close(handle, now_ms());
                return Err(error);
            }
            Ok(handle)
        })?;
        Ok(Self { handle })
    }

    /// Waits for someone to connect, and says who that is.
    pub fn accept(&self, timeout: Timeout) -> Result<(TcpStream, SocketAddr), SocketError> {
        let deadline = Deadline::new(timeout);
        loop {
            match with_stack(|stack| stack.tcp_accept(self.handle)) {
                Ok(handle) => {
                    let peer = lock().stack.tcp_remote(handle).ok_or(SocketError::NotConnected)?;
                    return Ok((TcpStream { handle }, peer));
                }
                Err(SocketError::WouldBlock) => {
                    if deadline.passed() {
                        return Err(would_block_to_timeout(SocketError::WouldBlock, timeout));
                    }
                }
                Err(other) => return Err(other),
            }
            if wait(tcp_event(self.handle), READABLE | FAILED, deadline).is_err() {
                return Err(would_block_to_timeout(SocketError::WouldBlock, timeout));
            }
        }
    }

    /// The port it's listening on, which can have been picked for it.
    pub fn local_port(&self) -> Option<u16> {
        lock().stack.tcp_local(self.handle).map(|(_, port)| port)
    }

    /// Its readiness, for waiting on.
    pub fn event(&self) -> &'static Event {
        tcp_event(self.handle)
    }

    #[cfg(CONFIG_POLL)]
    pub fn poll_event(&self) -> PollEvent {
        PollEvent::event(self.event(), READABLE, EventMode::Any)
    }
}

#[cfg(CONFIG_NET_TCP)]
impl Drop for TcpListener {
    fn drop(&mut self) {
        let handle = self.handle;
        with_stack(|stack| {
            let _ = stack.tcp_close(handle, now_ms());
        });
    }
}

/// A UDP socket.
#[cfg(CONFIG_NET_UDP)]
pub struct UdpSocket {
    handle: UdpHandle,
}

#[cfg(CONFIG_NET_UDP)]
impl UdpSocket {
    fn event_of(handle: UdpHandle) -> &'static Event {
        &EVENTS[super::tcp_sizes::SOCKETS + handle.0]
    }

    /// A socket with a local address: port 0 picks one, and an address of nothing means any of them.
    pub fn bind(local: SocketAddr) -> Result<Self, SocketError> {
        start();
        let handle = with_stack(|stack| {
            let handle = stack.udp_open()?;
            if let Err(error) = stack.udp_bind(handle, local) {
                let _ = stack.udp_close(handle, super::now_ms());
                return Err(error);
            }
            Ok(handle)
        })?;
        Ok(Self { handle })
    }

    /// Fixes who datagrams go to by default, and who's listened to.
    pub fn connect(&self, remote: SocketAddr) -> Result<(), SocketError> {
        with_stack(|stack| stack.udp_connect(self.handle, remote))
    }

    pub fn local_port(&self) -> Result<u16, SocketError> {
        with_stack(|stack| stack.udp_local_port(self.handle))
    }

    fn send_inner(&self, to: Option<SocketAddr>, data: &[u8], timeout: Timeout) -> Result<(), SocketError> {
        let deadline = Deadline::new(timeout);
        loop {
            match with_stack(|stack| stack.udp_send(self.handle, to, data)) {
                Err(SocketError::WouldBlock) => {
                    if deadline.passed() {
                        return Err(would_block_to_timeout(SocketError::WouldBlock, timeout));
                    }
                }
                other => return other,
            }
            // Room for this one could be less than what makes it writable, so give the thread a moment.
            if wait(Self::event_of(self.handle), WRITABLE | FAILED, deadline).is_err() {
                return Err(would_block_to_timeout(SocketError::WouldBlock, timeout));
            }
            crate::thread::yield_now();
        }
    }

    /// Queues a datagram, waiting for room in its queue if there's none. That's as much as it can say:
    /// whether it goes depends on who's out there. A neighbour nobody can find gives `TimedOut` on the next send.
    pub fn send_to(&self, data: &[u8], to: SocketAddr, timeout: Timeout) -> Result<(), SocketError> {
        self.send_inner(Some(to), data, timeout)
    }

    /// The same, to whoever it's connected to.
    pub fn send(&self, data: &[u8], timeout: Timeout) -> Result<(), SocketError> {
        self.send_inner(None, data, timeout)
    }

    /// Waits for what's been queued to have been handed to the interface, which dropping the socket doesn't do. That
    /// sends it in its own time, so a machine that stops or resets right after can still keep it back. Only an
    /// answer says that it got there.
    pub fn flush(&self, timeout: Timeout) -> Result<(), SocketError> {
        let deadline = Deadline::new(timeout);
        loop {
            if lock().stack.udp_sent_all(self.handle) {
                return Ok(());
            }
            if deadline.passed() {
                return Err(SocketError::TimedOut);
            }
            crate::thread::sleep(1);
        }
    }

    /// Takes a datagram, and says how much of it there was to fit in the buffer and who it's from. The rest
    /// of one too long for the buffer is lost.
    pub fn recv_from(&self, out: &mut [u8], timeout: Timeout) -> Result<(usize, SocketAddr), SocketError> {
        let deadline = Deadline::new(timeout);
        loop {
            match with_stack(|stack| stack.udp_recv(self.handle, out)) {
                Err(SocketError::WouldBlock) => {
                    if deadline.passed() {
                        return Err(would_block_to_timeout(SocketError::WouldBlock, timeout));
                    }
                }
                other => return other,
            }
            if wait(Self::event_of(self.handle), READABLE | FAILED, deadline).is_err() {
                return Err(would_block_to_timeout(SocketError::WouldBlock, timeout));
            }
        }
    }

    /// Joins a multicast group on an interface, as `IP_ADD_MEMBERSHIP` and `IPV6_JOIN_GROUP` do. Datagrams to it
    /// on this socket's port come to it until it leaves, or is dropped. Each socket can be in four.
    pub fn join_multicast(&self, interface: super::Interface, group: IpAddr) -> Result<(), SocketError> {
        with_stack(|stack| stack.udp_join(self.handle, interface.index(), group, super::now_ms()))
    }

    /// Leaves a group it joined: `IP_DROP_MEMBERSHIP`, `IPV6_LEAVE_GROUP`.
    pub fn leave_multicast(&self, interface: super::Interface, group: IpAddr) -> Result<(), SocketError> {
        with_stack(|stack| stack.udp_leave(self.handle, interface.index(), group, super::now_ms()))
    }

    /// The TTL or hop limit of what it sends to groups: `IP_MULTICAST_TTL`, `IPV6_MULTICAST_HOPS`. It's 1 unless
    /// set, as with Zephyr's `NET_INITIAL_MCAST_TTL`, so that they stay on the link.
    pub fn set_multicast_ttl(&self, ttl: u8) -> Result<(), SocketError> {
        with_stack(|stack| stack.udp_set_multicast_ttl(self.handle, ttl))
    }

    /// Its readiness, for waiting on.
    pub fn event(&self) -> &'static Event {
        Self::event_of(self.handle)
    }

    #[cfg(CONFIG_POLL)]
    pub fn poll_event(&self, mask: u32) -> PollEvent {
        PollEvent::event(self.event(), mask, EventMode::Any)
    }

    /// Captures every frame an interface takes in or sends, or every interface's, to where this socket is
    /// connected, a datagram each, as Zephyr's `net_capture_setup` and `net_capture_enable` do, but with no IPIP
    /// tunnel: whoever collects them can write them to a pcap file as they are. Until
    /// [`super::capture_stop`], or this socket is dropped.
    #[cfg(CONFIG_NET_CAPTURE)]
    pub fn capture(&self, interface: Option<super::Interface>) -> Result<(), SocketError> {
        with_stack(|stack| stack.capture_start(self.handle, interface.map(super::Interface::index)))
    }
}

#[cfg(CONFIG_NET_UDP)]
impl Drop for UdpSocket {
    fn drop(&mut self) {
        let handle = self.handle;
        with_stack(|stack| {
            let _ = stack.udp_close(handle, super::now_ms());
        });
    }
}

#[cfg(CONFIG_NET_SOCKETS_PACKET)]
pub use hermes_kcore::net::stack::{ETH_P_ALL, LinkAddr, PacketKind};

/// A packet socket, as Zephyr's `AF_PACKET` ones are: raw frames, or what's after their Ethernet header, of
/// one type or all, on one interface or any. It sees every frame its interfaces' devices take in, whoever
/// it's for, while the stack goes on having them too. What it sends goes out as it is, or with a header written
/// from where it's to.
#[cfg(CONFIG_NET_SOCKETS_PACKET)]
pub struct PacketSocket {
    handle: hermes_kcore::net::stack::PacketHandle,
}

#[cfg(CONFIG_NET_SOCKETS_PACKET)]
impl PacketSocket {
    fn event_of(handle: hermes_kcore::net::stack::PacketHandle) -> &'static Event {
        &EVENTS[super::tcp_sizes::SOCKETS + super::udp_sizes::SOCKETS + handle.0]
    }

    /// `socket(AF_PACKET, SOCK_RAW or SOCK_DGRAM, htons(protocol))` and `bind` to an interface, or none for any.
    pub fn bind(kind: PacketKind, protocol: u16, interface: Option<super::Interface>) -> Result<Self, SocketError> {
        start();
        let handle = with_stack(|stack| stack.packet_open(kind, protocol, interface.map(super::Interface::index)))?;
        Ok(Self { handle })
    }

    /// Queues a frame to go: a whole one for a raw socket, to `to`'s interface or the one it's bound to, or what
    /// goes after the header for a datagram socket, which `to` says.
    pub fn send_to(&self, data: &[u8], to: Option<LinkAddr>, timeout: Timeout) -> Result<(), SocketError> {
        let deadline = Deadline::new(timeout);
        loop {
            match with_stack(|stack| stack.packet_send(self.handle, to, data)) {
                Err(SocketError::WouldBlock) => {
                    if deadline.passed() {
                        return Err(would_block_to_timeout(SocketError::WouldBlock, timeout));
                    }
                }
                other => return other,
            }
            if wait(Self::event_of(self.handle), WRITABLE | FAILED, deadline).is_err() {
                return Err(would_block_to_timeout(SocketError::WouldBlock, timeout));
            }
            crate::thread::yield_now();
        }
    }

    /// Takes a frame, as much as fits, and says how much that was and where it's from.
    pub fn recv_from(&self, out: &mut [u8], timeout: Timeout) -> Result<(usize, LinkAddr), SocketError> {
        let deadline = Deadline::new(timeout);
        loop {
            match with_stack(|stack| stack.packet_recv(self.handle, out)) {
                Err(SocketError::WouldBlock) => {
                    if deadline.passed() {
                        return Err(would_block_to_timeout(SocketError::WouldBlock, timeout));
                    }
                }
                other => return other,
            }
            if wait(Self::event_of(self.handle), READABLE | FAILED, deadline).is_err() {
                return Err(would_block_to_timeout(SocketError::WouldBlock, timeout));
            }
        }
    }

    /// Its readiness, for waiting on.
    pub fn event(&self) -> &'static Event {
        Self::event_of(self.handle)
    }
}

#[cfg(CONFIG_NET_SOCKETS_PACKET)]
impl Drop for PacketSocket {
    fn drop(&mut self) {
        let handle = self.handle;
        with_stack(|stack| stack.packet_close(handle));
    }
}
