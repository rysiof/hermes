//! `NET_SOCKETS_POSIX_NAMES`: BSD sockets on file descriptors, over `hermes::net::socket`'s TCP and UDP.
//!
//! A socket is made unbound, and becomes the kernel's kind of socket by what's done with it: `listen` makes
//! a listener of TCP's, `connect` a stream, `bind` or the first `sendto` a UDP socket. A call that waits
//! does it in slices of [`SLICE_MS`], with the descriptor let go between them, so that one thread's
//! `recv` doesn't hold up another's `send` on the same socket.

use crate::errno::{self, code};
use crate::fd::{self, Kind, O_NONBLOCK, Using};
use crate::time;
use core::ffi::{c_int, c_long, c_void};
use core::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6};
use hermes::net::socket::SocketError;
#[cfg(CONFIG_NET_UDP)]
use hermes::net::socket::UdpSocket;
#[cfg(CONFIG_NET_TCP)]
use hermes::net::socket::{TcpListener, TcpStream};
use hermes::time::Timeout;

const AF_INET: c_int = 2;
const AF_INET6: c_int = 10;
const SOCK_STREAM: c_int = 1;
const SOCK_DGRAM: c_int = 2;
const SOCK_NONBLOCK: c_int = 0o4000;
const SOL_SOCKET: c_int = 1;
const SO_REUSEADDR: c_int = 2;
const SO_ERROR: c_int = 4;
const SO_KEEPALIVE: c_int = 9;
const SO_RCVTIMEO: c_int = 20;
const SO_SNDTIMEO: c_int = 21;
const IPPROTO_TCP: c_int = 6;
const TCP_NODELAY: c_int = 1;
const MSG_PEEK: c_int = 0x2;
const MSG_DONTWAIT: c_int = 0x40;
const MSG_WAITALL: c_int = 0x100;
const SLICE_MS: u64 = 10;

pub enum State {
    Unbound {
        local: Option<SocketAddr>,
    },
    #[cfg(CONFIG_NET_TCP)]
    Listener(TcpListener),
    #[cfg(CONFIG_NET_TCP)]
    Stream(TcpStream),
    #[cfg(CONFIG_NET_UDP)]
    Datagram(UdpSocket),
}

pub struct Socket {
    stream: bool,
    family: c_int,
    state: State,
    nodelay: bool,
    /// SO_RCVTIMEO and SO_SNDTIMEO, in nanoseconds, or forever.
    receive_timeout: Option<i64>,
    send_timeout: Option<i64>,
}

fn error(error: SocketError) -> c_int {
    match error {
        SocketError::BadHandle => code::EBADF,
        SocketError::NoSockets => code::ENOBUFS,
        SocketError::AddressInUse => code::EADDRINUSE,
        SocketError::Unsupported => code::EOPNOTSUPP,
        SocketError::NoRoute => code::ENETUNREACH,
        SocketError::WouldBlock => code::EAGAIN,
        SocketError::TooLong => code::EMSGSIZE,
        SocketError::NotConnected => code::ENOTCONN,
        SocketError::InvalidState => code::EINVAL,
        SocketError::Refused => code::ECONNREFUSED,
        SocketError::Reset => code::ECONNRESET,
        SocketError::TimedOut => code::ETIMEDOUT,
    }
}

/// What a socket is ready for now, as `poll` has it, and the event that says when that changes: none for one
/// that isn't a kernel socket yet. An unconnected stream has hung up, as on Linux; an unbound datagram socket
/// can be written to.
#[cfg(CONFIG_ZVFS_POLL)]
pub fn readiness(socket: &Socket) -> (core::ffi::c_short, Option<&'static hermes::sync::Event>) {
    use crate::posix::poll::{POLLERR, POLLHUP, POLLIN, POLLOUT};
    use hermes::net::{FAILED, READABLE, WRITABLE};
    let event = match &socket.state {
        State::Unbound { .. } => return (if socket.stream { POLLHUP } else { POLLOUT }, None),
        #[cfg(CONFIG_NET_TCP)]
        State::Listener(listener) => listener.event(),
        #[cfg(CONFIG_NET_TCP)]
        State::Stream(stream) => stream.event(),
        #[cfg(CONFIG_NET_UDP)]
        State::Datagram(udp) => udp.event(),
    };
    let bits = event.bits();
    let mut ready = 0;
    if bits & READABLE != 0 {
        ready |= POLLIN;
    }
    if bits & WRITABLE != 0 {
        ready |= POLLOUT;
    }
    if bits & FAILED != 0 {
        ready |= POLLERR;
    }
    (ready, Some(event))
}

pub fn is_socket(open: &Using) -> bool {
    matches!(&*open.lock(), Kind::Socket(_))
}

/// Runs `call` on the socket in slices of time, until it does something other than wait, or `timeout`
/// nanoseconds have gone, or at once for one that's nonblocking. Running out of time is EAGAIN, as it is
/// for sockets.
fn waiting<T>(
    open: &Using,
    nonblocking: bool,
    timeout: Option<i64>,
    mut call: impl FnMut(&mut Socket, Timeout) -> Result<T, SocketError>,
) -> Result<T, c_int> {
    let nonblocking = nonblocking || open.nonblocking();
    let deadline = timeout.map(|t| time::monotonic_nanos().saturating_add(t));
    loop {
        let slice = if nonblocking {
            Timeout::NoWait
        } else {
            let left = deadline.map_or(i64::MAX, |d| d - time::monotonic_nanos());
            Timeout::from_micros((left.max(0) as u64 / 1000).clamp(1, SLICE_MS * 1000))
        };
        let result = {
            let mut guard = open.lock();
            #[allow(irrefutable_let_patterns)]
            let Kind::Socket(socket) = &mut *guard else {
                return Err(code::ENOTSOCK);
            };
            call(socket, slice)
        };
        match result {
            Err(SocketError::WouldBlock | SocketError::TimedOut)
                if !nonblocking && deadline.is_none_or(|d| time::monotonic_nanos() < d) => {}
            Err(SocketError::WouldBlock | SocketError::TimedOut) => return Err(code::EAGAIN),
            other => return other.map_err(error),
        }
    }
}

/// An address from C's `struct sockaddr_in` or `sockaddr_in6`.
///
/// # Safety
/// `address` is `length` bytes C can read.
unsafe fn from_c(address: *const c_void, length: u32) -> Result<SocketAddr, c_int> {
    if address.is_null() || length < 2 {
        return Err(code::EINVAL);
    }
    // SAFETY: as the caller says, and at least the family is there.
    let family = c_int::from(unsafe { address.cast::<u16>().read_unaligned() });
    let bytes = |at: usize, n: usize| -> Result<&[u8], c_int> {
        if (at + n) as u32 > length {
            return Err(code::EINVAL);
        }
        // SAFETY: within `length`, as just checked.
        Ok(unsafe { core::slice::from_raw_parts(address.cast::<u8>().add(at), n) })
    };
    let port = u16::from_be_bytes(bytes(2, 2)?.try_into().unwrap_or_default());
    match family {
        AF_INET => {
            let ip: [u8; 4] = bytes(4, 4)?.try_into().unwrap_or_default();
            Ok(SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::from(ip), port)))
        }
        AF_INET6 => {
            let ip: [u8; 16] = bytes(8, 16)?.try_into().unwrap_or_default();
            Ok(SocketAddr::V6(SocketAddrV6::new(Ipv6Addr::from(ip), port, 0, 0)))
        }
        _ => Err(code::EAFNOSUPPORT),
    }
}

/// Writes `address` as C's, as much as there's room for, and says its whole length.
///
/// # Safety
/// `out` is null, or `*length` bytes C can write, and `length` somewhere it can read and write the length.
unsafe fn to_c(address: SocketAddr, out: *mut c_void, length: *mut u32) {
    if out.is_null() || length.is_null() {
        return;
    }
    let mut bytes = [0u8; 28];
    let size = match address {
        SocketAddr::V4(v4) => {
            bytes[..2].copy_from_slice(&(AF_INET as u16).to_ne_bytes());
            bytes[2..4].copy_from_slice(&v4.port().to_be_bytes());
            bytes[4..8].copy_from_slice(&v4.ip().octets());
            16
        }
        SocketAddr::V6(v6) => {
            bytes[..2].copy_from_slice(&(AF_INET6 as u16).to_ne_bytes());
            bytes[2..4].copy_from_slice(&v6.port().to_be_bytes());
            bytes[8..24].copy_from_slice(&v6.ip().octets());
            28
        }
    };
    // SAFETY: as the caller says.
    unsafe {
        let room = (*length as usize).min(size);
        core::ptr::copy_nonoverlapping(bytes.as_ptr(), out.cast::<u8>(), room);
        length.write(size as u32);
    }
}

#[unsafe(no_mangle)]
extern "C" fn socket(domain: c_int, kind: c_int, protocol: c_int) -> c_int {
    if domain != AF_INET && domain != AF_INET6 {
        return errno::fail(code::EAFNOSUPPORT);
    }
    let stream = match kind & !SOCK_NONBLOCK {
        SOCK_STREAM if cfg!(CONFIG_NET_TCP) && (protocol == 0 || protocol == IPPROTO_TCP) => true,
        SOCK_DGRAM if cfg!(CONFIG_NET_UDP) && (protocol == 0 || protocol == 17) => false,
        SOCK_STREAM | SOCK_DGRAM => return errno::fail(code::EPROTONOSUPPORT),
        _ => return errno::fail(code::EINVAL),
    };
    let socket = Socket {
        stream,
        family: domain,
        state: State::Unbound { local: None },
        nodelay: false,
        receive_timeout: None,
        send_timeout: None,
    };
    let flags = if kind & SOCK_NONBLOCK != 0 { O_NONBLOCK } else { 0 } | fd::O_RDWR;
    match fd::install(Kind::Socket(socket), flags) {
        Ok(fd) => fd,
        Err(error) => errno::fail(error),
    }
}

fn get(fd: c_int) -> Result<Using, c_int> {
    let open = fd::get(fd)?;
    if !is_socket(&open) {
        return Err(code::ENOTSOCK);
    }
    Ok(open)
}

/// Runs `call` on the socket `fd` is, once, with it held.
fn with_socket<T>(fd: c_int, call: impl FnOnce(&mut Socket) -> Result<T, c_int>) -> Result<T, c_int> {
    let open = get(fd)?;
    let mut guard = open.lock();
    #[allow(irrefutable_let_patterns)]
    let Kind::Socket(socket) = &mut *guard else {
        return Err(code::ENOTSOCK);
    };
    call(socket)
}

fn result(result: Result<(), c_int>) -> c_int {
    match result {
        Ok(()) => 0,
        Err(error) => errno::fail(error),
    }
}

/// # Safety
/// `address` is `length` bytes C can read.
#[unsafe(no_mangle)]
unsafe extern "C" fn bind(fd: c_int, address: *const c_void, length: u32) -> c_int {
    // SAFETY: as the caller says.
    let local = match unsafe { from_c(address, length) } {
        Ok(local) => local,
        Err(error) => return errno::fail(error),
    };
    result(with_socket(fd, |socket| {
        let State::Unbound { local: bound } = &mut socket.state else {
            return Err(code::EINVAL);
        };
        if socket.stream {
            *bound = Some(local);
            return Ok(());
        }
        #[cfg(CONFIG_NET_UDP)]
        {
            socket.state = State::Datagram(UdpSocket::bind(local).map_err(error)?);
            Ok(())
        }
        #[cfg(not(CONFIG_NET_UDP))]
        Err(code::EPROTONOSUPPORT)
    }))
}

#[unsafe(no_mangle)]
extern "C" fn listen(fd: c_int, backlog: c_int) -> c_int {
    result(with_socket(fd, |socket| {
        if !socket.stream {
            return Err(code::EOPNOTSUPP);
        }
        let State::Unbound { local } = socket.state else {
            #[cfg(CONFIG_NET_TCP)]
            if matches!(socket.state, State::Listener(_)) {
                return Ok(());
            }
            return Err(code::EINVAL);
        };
        #[cfg(CONFIG_NET_TCP)]
        {
            let any = if socket.family == AF_INET6 {
                IpAddr::V6(Ipv6Addr::UNSPECIFIED)
            } else {
                IpAddr::V4(Ipv4Addr::UNSPECIFIED)
            };
            let local = local.unwrap_or(SocketAddr::new(any, 0));
            socket.state = State::Listener(TcpListener::bind(local, backlog.clamp(1, 8) as usize).map_err(error)?);
            Ok(())
        }
        #[cfg(not(CONFIG_NET_TCP))]
        {
            let _ = (local, backlog);
            Err(code::EOPNOTSUPP)
        }
    }))
}

/// # Safety
/// `address` and `length` are null, or as `to_c` says.
#[unsafe(no_mangle)]
unsafe extern "C" fn accept(fd: c_int, address: *mut c_void, length: *mut u32) -> c_int {
    #[cfg(CONFIG_NET_TCP)]
    {
        let open = match get(fd) {
            Ok(open) => open,
            Err(error) => return errno::fail(error),
        };
        let accepted = waiting(&open, false, None, |socket, slice| match &socket.state {
            State::Listener(listener) => listener.accept(slice),
            _ => Err(SocketError::InvalidState),
        });
        let (stream, peer) = match accepted {
            Ok(accepted) => accepted,
            Err(error) => return errno::fail(error),
        };
        let family = with_socket(fd, |socket| Ok(socket.family)).unwrap_or(AF_INET);
        // SAFETY: as the caller says.
        unsafe { to_c(peer, address, length) };
        let socket = Socket {
            stream: true,
            family,
            state: State::Stream(stream),
            nodelay: false,
            receive_timeout: None,
            send_timeout: None,
        };
        match fd::install(Kind::Socket(socket), fd::O_RDWR) {
            Ok(fd) => fd,
            Err(error) => errno::fail(error),
        }
    }
    #[cfg(not(CONFIG_NET_TCP))]
    {
        let _ = (fd, address, length);
        errno::fail(code::EOPNOTSUPP)
    }
}

/// # Safety
/// `address` is `length` bytes C can read.
#[unsafe(no_mangle)]
unsafe extern "C" fn connect(fd: c_int, address: *const c_void, length: u32) -> c_int {
    // SAFETY: as the caller says.
    let remote = match unsafe { from_c(address, length) } {
        Ok(remote) => remote,
        Err(error) => return errno::fail(error),
    };
    let open = match get(fd) {
        Ok(open) => open,
        Err(error) => return errno::fail(error),
    };
    let stream = with_socket(fd, |socket| Ok(socket.stream)).unwrap_or(false);
    if !stream {
        #[cfg(CONFIG_NET_UDP)]
        return result(with_socket(fd, |socket| {
            if let State::Unbound { local } = socket.state {
                let any = SocketAddr::new(
                    if remote.is_ipv6() {
                        IpAddr::V6(Ipv6Addr::UNSPECIFIED)
                    } else {
                        IpAddr::V4(Ipv4Addr::UNSPECIFIED)
                    },
                    0,
                );
                socket.state = State::Datagram(UdpSocket::bind(local.unwrap_or(any)).map_err(error)?);
            }
            match &socket.state {
                State::Datagram(udp) => udp.connect(remote).map_err(error),
                _ => Err(code::EINVAL),
            }
        }));
        #[cfg(not(CONFIG_NET_UDP))]
        return errno::fail(code::EPROTONOSUPPORT);
    }
    #[cfg(CONFIG_NET_TCP)]
    {
        // Connecting waits as long as the kernel's connect does, which is its own timeout, all at once.
        let made = {
            let mut guard = open.lock();
            #[allow(irrefutable_let_patterns)]
            let Kind::Socket(socket) = &mut *guard else {
                return errno::fail(code::ENOTSOCK);
            };
            match &socket.state {
                State::Unbound { .. } => {}
                State::Stream(stream) if stream.is_connecting() => return errno::fail(code::EALREADY),
                State::Stream(_) => return errno::fail(code::EISCONN),
                _ => return errno::fail(code::EINVAL),
            }
            // Without waiting: it's connecting, and `poll` says when it's done, and SO_ERROR how.
            if open.nonblocking() {
                return match TcpStream::connect_nonblocking(remote) {
                    Ok(mut stream) => {
                        if socket.nodelay {
                            let _ = stream.set_nodelay(true);
                        }
                        socket.state = State::Stream(stream);
                        errno::fail(code::EINPROGRESS)
                    }
                    Err(e) => errno::fail(error(e)),
                };
            }
            TcpStream::connect(remote, Timeout::Forever).map(|stream| {
                if socket.nodelay {
                    let mut stream = stream;
                    let _ = stream.set_nodelay(true);
                    socket.state = State::Stream(stream);
                } else {
                    socket.state = State::Stream(stream);
                }
            })
        };
        match made {
            Ok(()) => 0,
            Err(SocketError::WouldBlock) => errno::fail(code::EINPROGRESS),
            Err(e) => errno::fail(error(e)),
        }
    }
    #[cfg(not(CONFIG_NET_TCP))]
    {
        let _ = open;
        errno::fail(code::EPROTONOSUPPORT)
    }
}

/// Sends from `data` to the connected peer, or to `to`: as much as there's room for, on TCP, and the whole
/// datagram on UDP.
pub fn send(open: &Using, data: &[u8], flags: c_int, to: Option<SocketAddr>) -> Result<usize, c_int> {
    let timeout = {
        let guard = open.lock();
        #[allow(irrefutable_let_patterns)]
        let Kind::Socket(socket) = &*guard else {
            return Err(code::ENOTSOCK);
        };
        socket.send_timeout
    };
    #[cfg(CONFIG_NET_UDP)]
    if let Some(to) = to {
        // A socket that's never been bound gets a port of its own, as it would on the first sendto.
        {
            let mut guard = open.lock();
            #[allow(irrefutable_let_patterns)]
            if let Kind::Socket(socket) = &mut *guard
                && !socket.stream
                && let State::Unbound { local } = socket.state
            {
                let any = SocketAddr::new(
                    if to.is_ipv6() {
                        IpAddr::V6(Ipv6Addr::UNSPECIFIED)
                    } else {
                        IpAddr::V4(Ipv4Addr::UNSPECIFIED)
                    },
                    0,
                );
                socket.state = State::Datagram(UdpSocket::bind(local.unwrap_or(any)).map_err(error)?);
            }
        }
        return waiting(
            open,
            flags & MSG_DONTWAIT != 0,
            timeout,
            |socket, slice| match &socket.state {
                State::Datagram(udp) => udp.send_to(data, to, slice).map(|()| data.len()),
                _ => Err(SocketError::NotConnected),
            },
        );
    }
    let _ = to;
    waiting(
        open,
        flags & MSG_DONTWAIT != 0,
        timeout,
        |socket, slice| match &mut socket.state {
            #[cfg(CONFIG_NET_TCP)]
            State::Stream(stream) => stream.write(data, slice),
            #[cfg(CONFIG_NET_UDP)]
            State::Datagram(udp) => udp.send(data, slice).map(|()| data.len()),
            _ => Err(SocketError::NotConnected),
        },
    )
}

/// Receives into `out`, and says who from, for UDP. 0 is the far end of a stream having finished.
pub fn receive(
    open: &Using,
    out: &mut [u8],
    flags: c_int,
    from: Option<&mut Option<SocketAddr>>,
) -> Result<usize, c_int> {
    if flags & MSG_PEEK != 0 {
        return Err(code::EOPNOTSUPP);
    }
    let timeout = {
        let guard = open.lock();
        #[allow(irrefutable_let_patterns)]
        let Kind::Socket(socket) = &*guard else {
            return Err(code::ENOTSOCK);
        };
        socket.receive_timeout
    };
    let mut sender = None;
    let mut got = 0;
    // MSG_WAITALL waits for all of it on a stream, or its end.
    loop {
        let n = waiting(
            open,
            flags & MSG_DONTWAIT != 0,
            timeout,
            |socket, slice| match &mut socket.state {
                #[cfg(CONFIG_NET_TCP)]
                State::Stream(stream) => stream.read(&mut out[got..], slice),
                #[cfg(CONFIG_NET_UDP)]
                State::Datagram(udp) => udp.recv_from(&mut out[got..], slice).map(|(n, peer)| {
                    sender = Some(peer);
                    n
                }),
                _ => Err(SocketError::NotConnected),
            },
        );
        let n = match n {
            Ok(n) => n,
            Err(error) if got > 0 && error == code::EAGAIN => break,
            Err(error) => return Err(error),
        };
        got += n;
        if flags & MSG_WAITALL == 0 || n == 0 || got == out.len() || sender.is_some() {
            break;
        }
    }
    if let Some(from) = from {
        *from = sender;
    }
    Ok(got)
}

/// # Safety
/// `data` is `length` bytes C can read.
#[unsafe(no_mangle)]
unsafe extern "C" fn sendto(
    fd: c_int,
    data: *const c_void,
    length: usize,
    flags: c_int,
    to: *const c_void,
    to_length: u32,
) -> isize {
    let to = if to.is_null() {
        None
    } else {
        // SAFETY: as the caller says.
        match unsafe { from_c(to, to_length) } {
            Ok(to) => Some(to),
            Err(error) => return errno::fail(error),
        }
    };
    if data.is_null() && length > 0 {
        return errno::fail(code::EFAULT);
    }
    let data = if length == 0 {
        &[][..]
    } else {
        // SAFETY: as the caller says.
        unsafe { core::slice::from_raw_parts(data.cast::<u8>(), length) }
    };
    match get(fd).and_then(|open| send(&open, data, flags, to)) {
        Ok(n) => n as isize,
        Err(error) => errno::fail(error),
    }
}

/// C's `send`, whose name this module's own `send` has.
///
/// # Safety
/// As for `sendto`.
#[unsafe(export_name = "send")]
unsafe extern "C" fn send_c(fd: c_int, data: *const c_void, length: usize, flags: c_int) -> isize {
    // SAFETY: as the caller says.
    unsafe { sendto(fd, data, length, flags, core::ptr::null(), 0) }
}

/// # Safety
/// `buffer` is `length` bytes C can write, and `from` and `from_length` null or as `to_c` says.
#[unsafe(no_mangle)]
unsafe extern "C" fn recvfrom(
    fd: c_int,
    buffer: *mut c_void,
    length: usize,
    flags: c_int,
    from: *mut c_void,
    from_length: *mut u32,
) -> isize {
    if buffer.is_null() && length > 0 {
        return errno::fail(code::EFAULT);
    }
    let out = if length == 0 {
        &mut [][..]
    } else {
        // SAFETY: as the caller says.
        unsafe { core::slice::from_raw_parts_mut(buffer.cast::<u8>(), length) }
    };
    let mut sender = None;
    match get(fd).and_then(|open| receive(&open, out, flags, Some(&mut sender))) {
        Ok(n) => {
            if let Some(sender) = sender {
                // SAFETY: as the caller says.
                unsafe { to_c(sender, from, from_length) };
            }
            n as isize
        }
        Err(error) => errno::fail(error),
    }
}

/// # Safety
/// As for `recvfrom`.
#[unsafe(no_mangle)]
unsafe extern "C" fn recv(fd: c_int, buffer: *mut c_void, length: usize, flags: c_int) -> isize {
    // SAFETY: as the caller says.
    unsafe { recvfrom(fd, buffer, length, flags, core::ptr::null_mut(), core::ptr::null_mut()) }
}

#[unsafe(no_mangle)]
extern "C" fn shutdown(fd: c_int, how: c_int) -> c_int {
    if !(0..=2).contains(&how) {
        return errno::fail(code::EINVAL);
    }
    result(with_socket(fd, |socket| match &mut socket.state {
        // Only the sending half can be shut, as TCP has it: a FIN. Reading on stops by itself.
        #[cfg(CONFIG_NET_TCP)]
        State::Stream(stream) if how != 0 => stream.shutdown().map_err(error),
        #[cfg(CONFIG_NET_TCP)]
        State::Stream(_) => Ok(()),
        _ => Err(code::ENOTCONN),
    }))
}

#[repr(C)]
struct Timeval {
    tv_sec: i64,
    tv_usec: c_long,
}

/// # Safety
/// `value` is `length` bytes C can read.
#[unsafe(no_mangle)]
unsafe extern "C" fn setsockopt(fd: c_int, level: c_int, name: c_int, value: *const c_void, length: u32) -> c_int {
    if value.is_null() {
        return errno::fail(code::EFAULT);
    }
    let int = || {
        if (length as usize) < size_of::<c_int>() {
            return Err(code::EINVAL);
        }
        // SAFETY: as the caller says, and it's an int's size.
        Ok(unsafe { value.cast::<c_int>().read_unaligned() })
    };
    let timeval = || {
        if (length as usize) < size_of::<Timeval>() {
            return Err(code::EINVAL);
        }
        // SAFETY: as the caller says, and it's a timeval's size.
        let tv = unsafe { value.cast::<Timeval>().read_unaligned() };
        if tv.tv_sec < 0 || !(0..1_000_000).contains(&tv.tv_usec) {
            return Err(code::EDOM);
        }
        let nanos = tv
            .tv_sec
            .saturating_mul(1_000_000_000)
            .saturating_add(time::wide(tv.tv_usec) * 1000);
        Ok((nanos != 0).then_some(nanos))
    };
    result(with_socket(fd, |socket| match (level, name) {
        (SOL_SOCKET, SO_REUSEADDR | SO_KEEPALIVE) => int().map(|_| ()),
        (SOL_SOCKET, SO_RCVTIMEO) => timeval().map(|t| socket.receive_timeout = t),
        (SOL_SOCKET, SO_SNDTIMEO) => timeval().map(|t| socket.send_timeout = t),
        (IPPROTO_TCP, TCP_NODELAY) => {
            let on = int()? != 0;
            socket.nodelay = on;
            match &mut socket.state {
                #[cfg(CONFIG_NET_TCP)]
                State::Stream(stream) => stream.set_nodelay(on).map_err(error),
                _ => Ok(()),
            }
        }
        _ => Err(code::ENOPROTOOPT),
    }))
}

/// # Safety
/// `value` is `*length` bytes C can write.
#[unsafe(no_mangle)]
unsafe extern "C" fn getsockopt(fd: c_int, level: c_int, name: c_int, value: *mut c_void, length: *mut u32) -> c_int {
    if value.is_null() || length.is_null() {
        return errno::fail(code::EFAULT);
    }
    let found = with_socket(fd, |socket| match (level, name) {
        #[cfg(CONFIG_NET_TCP)]
        (SOL_SOCKET, SO_ERROR) => Ok(match &socket.state {
            State::Stream(stream) => stream.error().map_or(0, error),
            _ => 0,
        }),
        #[cfg(not(CONFIG_NET_TCP))]
        (SOL_SOCKET, SO_ERROR) => Ok(0),
        (SOL_SOCKET, SO_REUSEADDR | SO_KEEPALIVE) => Ok(0),
        (IPPROTO_TCP, TCP_NODELAY) => Ok(c_int::from(socket.nodelay)),
        _ => Err(code::ENOPROTOOPT),
    });
    match found {
        Ok(int) => {
            // SAFETY: as the caller says.
            unsafe {
                if (*length as usize) < size_of::<c_int>() {
                    return errno::fail(code::EINVAL);
                }
                value.cast::<c_int>().write_unaligned(int);
                length.write(size_of::<c_int>() as u32);
            }
            0
        }
        Err(error) => errno::fail(error),
    }
}

fn unspecified(family: c_int, port: u16) -> SocketAddr {
    if family == AF_INET6 {
        SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), port)
    } else {
        SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), port)
    }
}

/// # Safety
/// As `to_c` says.
#[unsafe(no_mangle)]
unsafe extern "C" fn getsockname(fd: c_int, address: *mut c_void, length: *mut u32) -> c_int {
    let local = with_socket(fd, |socket| match &socket.state {
        State::Unbound { local } => Ok(local.unwrap_or(unspecified(socket.family, 0))),
        #[cfg(CONFIG_NET_TCP)]
        State::Listener(listener) => Ok(unspecified(socket.family, listener.local_port().unwrap_or(0))),
        #[cfg(CONFIG_NET_TCP)]
        State::Stream(stream) => stream.local_addr().ok_or(code::ENOTCONN),
        #[cfg(CONFIG_NET_UDP)]
        State::Datagram(udp) => Ok(unspecified(socket.family, udp.local_port().map_err(error)?)),
    });
    match local {
        Ok(local) => {
            // SAFETY: as the caller says.
            unsafe { to_c(local, address, length) };
            0
        }
        Err(error) => errno::fail(error),
    }
}

/// # Safety
/// As `to_c` says.
#[unsafe(no_mangle)]
unsafe extern "C" fn getpeername(fd: c_int, address: *mut c_void, length: *mut u32) -> c_int {
    let peer = with_socket(fd, |socket| match &socket.state {
        #[cfg(CONFIG_NET_TCP)]
        State::Stream(stream) => stream.peer_addr().ok_or(code::ENOTCONN),
        _ => Err(code::ENOTCONN),
    });
    match peer {
        Ok(peer) => {
            // SAFETY: as the caller says.
            unsafe { to_c(peer, address, length) };
            0
        }
        Err(error) => errno::fail(error),
    }
}
