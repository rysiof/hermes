//! The shell over SSH, Zephyr's `SSH_SERVER` with its shell: `hermes_crypto::ssh`'s server on a TCP connection at a
//! time on `CONFIG_SSH_PORT`, on a thread of its own started by [`start`], with the host key and users the
//! application gives it. A session's `exec` runs one command and says how it ended; its `shell` is a shell of its
//! own, with its own line and history, which echoes what's typed if the client has a terminal (`pty-req`).
//!
//! Output is made with interrupts masked, as for the console, so it's held here and sent as the session's data once
//! they're not, as far as the client's window goes: a client that stops reading holds the shell up until it reads
//! again or `SEND_TIMEOUT` passes, and is then let go. What doesn't fit while waiting is lost and counted.

extern crate alloc;

use super::{Port, Session};
use crate::crypto::rng;
use crate::lock::{KCell, KernelGuard};
use crate::net::socket::{TcpListener, TcpStream};
use crate::time::Timeout;
use alloc::boxed::Box;
use alloc::vec;
use core::cell::UnsafeCell;
use core::net::{IpAddr, Ipv4Addr, SocketAddr};
use core::sync::atomic::{AtomicU32, Ordering};
#[cfg(not(target_has_atomic = "ptr"))]
use hermes_arch_api::atomic::*;
use hermes_crypto::ssh::{Buffers, DISCONNECT_BY_APPLICATION, Handler, MAX_PACKET, Server};
pub use hermes_crypto::ssh::{ServerConfig, User};
use hermes_kcore::buf::ring_buffer::RingBuffer;

const PORT_NUMBER: u16 = hermes_config::SSH_PORT as u16;
const SEND_TIMEOUT: Timeout = Timeout::from_millis(5000);
/// How long a client has to log in, as OpenSSH's LoginGraceTime: one that doesn't is let go, so that it can't hold
/// the one connection there is.
const LOGIN_GRACE: Timeout = Timeout::from_millis(hermes_config::SSH_LOGIN_GRACE_TIME as u64 * 1000);
const PENDING: usize = 2048;
/// A command line of `exec`'s.
const LINE: usize = 256;

static PENDING_OUT: KCell<RingBuffer<PENDING>> = KCell::new(RingBuffer::new());
static LOST: AtomicU32 = AtomicU32::new(0);
static GRACE_EXPIRED: AtomicU32 = AtomicU32::new(0);

type Ssh = Server<'static, Box<[u8]>>;

/// The connection and the server on it, which only this module's thread touches: commands run on it too.
struct Connection(UnsafeCell<Option<(TcpStream, Ssh)>>);

// SAFETY: only the SSH thread reads or writes it; see `connection`.
unsafe impl Sync for Connection {}

static CONNECTION: Connection = Connection(UnsafeCell::new(None));

fn connection() -> &'static mut Option<(TcpStream, Ssh)> {
    // SAFETY: only ever called on the SSH thread, by its loop and by `drain`, which runs from commands on that
    // thread, and never while another borrow is live: each use ends before the next begins.
    unsafe { &mut *CONNECTION.0.get() }
}

fn put(bytes: &[u8]) {
    let mut guard = KernelGuard::lock();
    let pending = PENDING_OUT.get(&mut guard.token);
    if pending.space() < bytes.len() {
        LOST.fetch_add(bytes.len() as u32, Ordering::Relaxed);
        return;
    }
    pending.put(bytes);
}

/// What came in while output was waiting for the client's window: typed, to be fed to the shell after.
struct Typed {
    bytes: [u8; 256],
    length: usize,
    command: Option<([u8; LINE], usize)>,
    shell: bool,
    pty: bool,
    eof: bool,
    closed: bool,
}

impl Typed {
    const fn new() -> Self {
        Self {
            bytes: [0; 256],
            length: 0,
            command: None,
            shell: false,
            pty: false,
            eof: false,
            closed: false,
        }
    }
}

impl Handler for Typed {
    fn pty(&mut self) {
        self.pty = true;
    }

    fn shell(&mut self) -> bool {
        self.shell = true;
        true
    }

    fn exec(&mut self, command: &[u8]) -> bool {
        if command.len() > LINE {
            return false;
        }
        let mut line = [0; LINE];
        line[..command.len()].copy_from_slice(command);
        self.command = Some((line, command.len()));
        true
    }

    fn data(&mut self, data: &[u8]) {
        let room = self.bytes.len() - self.length;
        let kept = data.len().min(room);
        self.bytes[self.length..self.length + kept].copy_from_slice(&data[..kept]);
        self.length += kept;
    }

    fn eof(&mut self) {
        self.eof = true;
    }

    fn closed(&mut self) {
        self.closed = true;
    }
}

/// The session's state between packets, which `drain` adds to while it waits for the window.
struct Pending(UnsafeCell<Typed>);

// SAFETY: as `Connection`.
unsafe impl Sync for Pending {}

static TYPED: Pending = Pending(UnsafeCell::new(Typed::new()));

fn typed() -> &'static mut Typed {
    // SAFETY: as `connection`.
    unsafe { &mut *TYPED.0.get() }
}

/// Sends what the server has to send. False if the connection's gone.
fn flush(tcp: &mut TcpStream, ssh: &mut Ssh) -> bool {
    let out = ssh.outgoing();
    if out.is_empty() {
        return true;
    }
    let count = out.len();
    if tcp.write_all(out, SEND_TIMEOUT).is_err() {
        return false;
    }
    ssh.sent(count);
    true
}

/// Reads what's come, waiting up to `timeout`, and has the server take it. False if the connection's gone.
fn pump(tcp: &mut TcpStream, ssh: &mut Ssh, timeout: Timeout) -> bool {
    let mut buffer = [0; 512];
    let count = match tcp.read(&mut buffer, timeout) {
        Ok(0) => return false,
        Ok(count) => count,
        Err(crate::net::SocketError::WouldBlock | crate::net::SocketError::TimedOut) => return true,
        Err(_) => return false,
    };
    let mut at = 0;
    while at < count {
        match ssh.receive(&buffer[at..count], typed()) {
            Ok(0) => {
                if !flush(tcp, ssh) {
                    return false;
                }
            }
            Ok(taken) => at += taken,
            Err(_) => {
                let _ = flush(tcp, ssh);
                return false;
            }
        }
    }
    flush(tcp, ssh)
}

fn drain() {
    let mut chunk = [0; 256];
    loop {
        let length = {
            let mut guard = KernelGuard::lock();
            PENDING_OUT.get(&mut guard.token).get(&mut chunk)
        };
        if length == 0 {
            return;
        }
        let Some((tcp, ssh)) = connection().as_mut() else {
            return;
        };
        let mut sent = 0;
        let deadline = crate::net::Deadline::new(SEND_TIMEOUT);
        while sent < length {
            match ssh.send_data(&chunk[sent..length]) {
                Ok(0) => {
                    // The client's window is shut: wait for it to open, or let the client go.
                    if deadline.passed() || !pump(tcp, ssh, Timeout::from_millis(50)) {
                        abandon();
                        return;
                    }
                }
                Ok(count) => sent += count,
                Err(_) => {
                    abandon();
                    return;
                }
            }
            if !flush(tcp, ssh) {
                abandon();
                return;
            }
        }
    }
}

/// Drops what's waiting and the connection.
fn abandon() {
    let mut guard = KernelGuard::lock();
    PENDING_OUT.get(&mut guard.token).reset();
    drop(guard);
    if let Some((tcp, _)) = connection().take() {
        tcp.abort();
    }
}

static SSH_PORT: Port = Port::new(put, drain);

/// Bytes of output lost for having no room, since boot.
pub fn lost() -> u32 {
    LOST.load(Ordering::Relaxed)
}

/// Connections let go for not logging in within `CONFIG_SSH_LOGIN_GRACE_TIME`, since boot.
pub fn grace_expired() -> u32 {
    GRACE_EXPIRED.load(Ordering::Relaxed)
}

/// One connection, from the key exchange until it goes.
fn serve(session: &mut Session) {
    let mut started = false;
    let grace = crate::net::Deadline::new(LOGIN_GRACE);
    loop {
        let Some((tcp, ssh)) = connection().as_mut() else {
            return;
        };
        // Until a user's logged in, reads wait only as long as the grace has left.
        let logged_in = ssh.user().is_some();
        let wait = if logged_in { Timeout::Forever } else { grace.remaining() };
        if !pump(tcp, ssh, wait) {
            return;
        }
        if ssh.user().is_none() && grace.passed() {
            ssh.disconnect(DISCONNECT_BY_APPLICATION);
            let _ = flush(tcp, ssh);
            GRACE_EXPIRED.fetch_add(1, Ordering::Relaxed);
            return;
        }
        let state = typed();
        if let Some((mut line, length)) = state.command.take() {
            SSH_PORT.set_echo(false);
            let status = super::run_line(&SSH_PORT, &mut line[..length]);
            let Some((tcp, ssh)) = connection().as_mut() else {
                return;
            };
            let _ = ssh.exit_status(status as u32);
            if !flush(tcp, ssh) {
                return;
            }
            continue;
        }
        if state.shell && !started {
            SSH_PORT.set_echo(state.pty);
            session.start();
            started = true;
        }
        let length = core::mem::take(&mut typed().length);
        let bytes = typed().bytes;
        for &byte in &bytes[..length] {
            // A terminal's Enter is CR; without one, lines end in LF.
            session.feed(if byte == b'\n' && !typed().pty { b'\r' } else { byte });
            if connection().is_none() {
                return;
            }
        }
        let state = typed();
        if started && (state.eof || state.closed) {
            let Some((tcp, ssh)) = connection().as_mut() else {
                return;
            };
            let _ = ssh.exit_status(0);
            let _ = flush(tcp, ssh);
            return;
        }
    }
}

static CONFIG: KCell<Option<ServerConfig<'static>>> = KCell::new(None);

fn ssh_main() {
    let any = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), PORT_NUMBER);
    let listener = loop {
        match TcpListener::bind(any, 1) {
            Ok(listener) => break listener,
            // The network may not be up yet.
            Err(_) => crate::thread::sleep(100),
        }
    };
    let config = {
        let mut guard = KernelGuard::lock();
        CONFIG.get(&mut guard.token).expect("started with a config")
    };
    let mut session = Session::new(&SSH_PORT);
    loop {
        let Ok((tcp, _)) = listener.accept(Timeout::Forever) else {
            crate::thread::sleep(10);
            continue;
        };
        let mut random = [0; 48];
        if rng::fill(&mut random).is_err() {
            tcp.abort();
            continue;
        }
        let ssh = Server::new(
            config,
            random,
            Buffers {
                rx: vec![0; MAX_PACKET + 64].into_boxed_slice(),
                tx: vec![0; 8 * 1024].into_boxed_slice(),
            },
        );
        let mut tcp = tcp;
        let _ = tcp.set_nodelay(true);
        *connection() = Some((tcp, ssh));
        *typed() = Typed::new();
        if let Some((tcp, ssh)) = connection().as_mut()
            && flush(tcp, ssh)
        {
            serve(&mut session);
        }
        if let Some((tcp, ssh)) = connection().take() {
            let mut tcp = tcp;
            let _ = flush(&mut tcp, &mut { ssh });
            let _ = tcp.shutdown();
        }
        {
            let mut guard = KernelGuard::lock();
            PENDING_OUT.get(&mut guard.token).reset();
        }
        SSH_PORT.reset();
        session = Session::new(&SSH_PORT);
    }
}

crate::thread!(
    THREAD,
    stack = hermes_config::SHELL_STACK_SIZE as usize,
    priority = hermes_config::SHELL_PRIORITY as u8,
    ssh_main
);

/// Starts the server, on `CONFIG_SSH_PORT`, with this host key and these users. Once.
pub fn start(config: ServerConfig<'static>) {
    {
        let mut guard = KernelGuard::lock();
        *CONFIG.get(&mut guard.token) = Some(config);
    }
    THREAD.start();
}
