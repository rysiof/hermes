//! The shell over telnet, Zephyr's `SHELL_BACKEND_TELNET`: a shell of its own, with its own line and history, for one
//! TCP connection at a time on `CONFIG_SHELL_TELNET_PORT`, on a thread of its own. The protocol is
//! `hermes_kcore::shell::telnet`'s: it says it'll echo and suppress go-ahead, answers what's asked of it, and
//! doubles 255s going out.
//!
//! Output is made with interrupts masked, as for the console, so it's held here and sent once they're not. What
//! doesn't fit in `CONFIG_SHELL_TELNET_LINE_BUF_SIZE` waiting to go is lost and counted, which a line at a time
//! never comes near. A client that stops reading gets `CONFIG_SHELL_TELNET_CLIENT_TIMEOUT_MS` to start again, and is
//! then let go. Like the console's, it has no login: anyone who can reach the port can run every command.

use super::{Port, Session};
use crate::lock::{KCell, KernelGuard};
use crate::net::socket::{TcpListener, TcpStream};
use crate::time::Timeout;
use core::cell::UnsafeCell;
use core::net::{IpAddr, Ipv4Addr, SocketAddr};
use core::sync::atomic::{AtomicU32, Ordering};
#[cfg(not(target_has_atomic = "ptr"))]
use hermes_arch_api::atomic::*;
use hermes_kcore::buf::ring_buffer::RingBuffer;
use hermes_kcore::shell::telnet::{self, Decoder, Input};

const PORT_NUMBER: u16 = hermes_config::SHELL_TELNET_PORT as u16;
const SEND_TIMEOUT: Timeout = Timeout::from_millis(hermes_config::SHELL_TELNET_CLIENT_TIMEOUT_MS as u64);
const PENDING: usize = hermes_config::SHELL_TELNET_LINE_BUF_SIZE as usize;

/// What's waiting to go, escaped already.
static PENDING_OUT: KCell<RingBuffer<PENDING>> = KCell::new(RingBuffer::new());
static LOST: AtomicU32 = AtomicU32::new(0);

/// The connection, which only this module's thread touches: commands run on it too.
struct Connection(UnsafeCell<Option<TcpStream>>);

// SAFETY: only the telnet thread reads or writes it; see `stream`.
unsafe impl Sync for Connection {}

static CONNECTION: Connection = Connection(UnsafeCell::new(None));

fn stream() -> &'static mut Option<TcpStream> {
    // SAFETY: only ever called on the telnet thread, by its loop and by `drain`, which runs from commands on that
    // thread, and never while another borrow is live: each use ends before the next begins.
    unsafe { &mut *CONNECTION.0.get() }
}

fn put(bytes: &[u8]) {
    let mut guard = KernelGuard::lock();
    let pending = PENDING_OUT.get(&mut guard.token);
    let mut escaped = [0; 32];
    let mut rest = bytes;
    while !rest.is_empty() {
        let (taken, written) = telnet::escape(rest, &mut escaped);
        if pending.space() < written {
            LOST.fetch_add(rest.len() as u32, Ordering::Relaxed);
            return;
        }
        pending.put(&escaped[..written]);
        rest = &rest[taken..];
    }
}

fn drain() {
    let mut chunk = [0; 64];
    loop {
        let length = {
            let mut guard = KernelGuard::lock();
            PENDING_OUT.get(&mut guard.token).get(&mut chunk)
        };
        if length == 0 {
            return;
        }
        let gone = match stream() {
            Some(connection) => connection.write_all(&chunk[..length], SEND_TIMEOUT).is_err(),
            None => true,
        };
        if gone {
            // Nobody to send it to, or not reading: drop the rest too, and the connection.
            let mut guard = KernelGuard::lock();
            PENDING_OUT.get(&mut guard.token).reset();
            if let Some(connection) = stream().take() {
                connection.abort();
            }
            return;
        }
    }
}

static TELNET_PORT: Port = Port::new(put, drain);

/// Bytes of output lost for having no room, since boot.
pub fn lost() -> u32 {
    LOST.load(Ordering::Relaxed)
}

fn send_raw(bytes: &[u8]) -> bool {
    stream()
        .as_mut()
        .is_some_and(|connection| connection.write_all(bytes, SEND_TIMEOUT).is_ok())
}

/// One client, from its greeting until it goes.
fn serve(session: &mut Session) {
    if !send_raw(&telnet::GREETING) {
        return;
    }
    session.start();
    let mut decoder = Decoder::new();
    let mut buffer = [0; 64];
    loop {
        let Some(connection) = stream().as_mut() else { return };
        let count = match connection.read(&mut buffer, Timeout::Forever) {
            Ok(0) | Err(_) => return,
            Ok(count) => count,
        };
        for &byte in &buffer[..count] {
            match decoder.feed(byte) {
                Input::None => {}
                Input::Data(data) => session.feed(data),
                // What the client asked for about echo, which the decoder's agreed to.
                Input::Reply(reply) if reply[2] == telnet::ECHO => {
                    TELNET_PORT.set_echo(decoder.echo());
                    if !send_raw(&reply) {
                        return;
                    }
                }
                Input::Reply(reply) => {
                    if !send_raw(&reply) {
                        return;
                    }
                }
            }
            if stream().is_none() {
                return;
            }
        }
    }
}

fn telnet_main() {
    let any = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), PORT_NUMBER);
    let listener = loop {
        match TcpListener::bind(any, 1) {
            Ok(listener) => break listener,
            // The network may not be up yet.
            Err(_) => crate::thread::sleep(100),
        }
    };
    let mut session = Session::new(&TELNET_PORT);
    loop {
        let Ok((connection, _)) = listener.accept(Timeout::Forever) else {
            crate::thread::sleep(10);
            continue;
        };
        let mut connection = connection;
        let _ = connection.set_nodelay(true);
        *stream() = Some(connection);
        serve(&mut session);
        // Closed as TCP closes, if it's still there.
        drop(stream().take());
        {
            let mut guard = KernelGuard::lock();
            PENDING_OUT.get(&mut guard.token).reset();
        }
        TELNET_PORT.reset();
        session = Session::new(&TELNET_PORT);
    }
}

crate::thread!(
    THREAD,
    stack = hermes_config::SHELL_STACK_SIZE as usize,
    priority = hermes_config::SHELL_PRIORITY as u8,
    telnet_main
);

fn start() -> Result<(), i32> {
    THREAD.start();
    Ok(())
}

hermes_kcore::sys_init!(start, Application, u32::MAX);
