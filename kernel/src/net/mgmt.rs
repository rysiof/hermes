//! `net_mgmt`'s events and the connection manager, after Zephyr's: each time the stack's thread has been
//! round, what addresses the interfaces have is held to what they had, and each change goes in a queue for
//! [`next_event`]: an address added or taken away, and the host becoming connected, with an address that
//! reaches beyond its link, or disconnected. The decisions are `kcore::net::conn_mgr`'s.
//!
//! ```ignore
//! match hermes::net::mgmt::next_event(Timeout::from_millis(5000))? {
//!     NetEvent::Connected => { /* NET_EVENT_L4_CONNECTED */ }
//!     _ => {}
//! }
//! ```

use super::{IFACES, NetStack, SocketError};
use crate::sync::{Locked, Semaphore};
use crate::time::Timeout;
use core::net::Ipv6Addr;
pub use hermes_kcore::net::conn_mgr::Event as NetEvent;
use hermes_kcore::net::conn_mgr::{Addresses, Tracker, V6};

const QUEUE: usize = hermes_config::NET_MGMT_EVENT_QUEUE_SIZE as usize;

struct State {
    tracker: Tracker<IFACES>,
    queue: [Option<NetEvent>; QUEUE],
    head: usize,
    count: usize,
    lost: u32,
}

static STATE: Locked<State> = Locked::new(State {
    tracker: Tracker::new(),
    queue: [None; QUEUE],
    head: 0,
    count: 0,
    lost: 0,
});

/// One for each event in the queue.
static QUEUED: Semaphore = Semaphore::new(0, QUEUE as u32);

fn state() -> crate::sync::LockedGuard<State> {
    match STATE.lock(Timeout::Forever) {
        Ok(guard) => guard,
        Err(error) => panic!("net_mgmt's lock: {error:?}"),
    }
}

/// Holds what the interfaces have now to what they had, and queues each change. Called by the stack's thread
/// with the stack locked, after each time round.
pub(super) fn update(stack: &NetStack) {
    let mut now = [Addresses::default(); IFACES];
    for (index, addresses) in now.iter_mut().enumerate() {
        addresses.v4 = stack.ipv4(index).map(|config| config.address);
        let mut v6 = [Ipv6Addr::UNSPECIFIED; V6];
        let count = stack.ipv6_addresses(index, &mut v6);
        for (slot, address) in addresses.v6.iter_mut().zip(&v6[..count]) {
            *slot = Some(*address);
        }
    }
    let mut guard = state();
    let state = &mut *guard;
    let mut queued = 0;
    let (queue, head, count, lost) = (&mut state.queue, &mut state.head, &mut state.count, &mut state.lost);
    state.tracker.update(&now, |event| {
        if matches!(event, NetEvent::Connected | NetEvent::Disconnected) && !cfg!(CONFIG_NET_CONNECTION_MANAGER) {
            return;
        }
        if *count == QUEUE {
            *lost = lost.wrapping_add(1);
            return;
        }
        queue[(*head + *count) % QUEUE] = Some(event);
        *count += 1;
        queued += 1;
    });
    drop(guard);
    for _ in 0..queued {
        QUEUED.give();
    }
}

/// The next event, waiting for one for as long as `timeout` says. Events nobody takes stay queued, up to
/// `CONFIG_NET_MGMT_EVENT_QUEUE_SIZE`, and those after are lost and counted.
pub fn next_event(timeout: Timeout) -> Result<NetEvent, SocketError> {
    super::start();
    QUEUED.take(timeout).map_err(|_| SocketError::TimedOut)?;
    let mut guard = state();
    let state = &mut *guard;
    let event = state.queue[state.head].take();
    state.head = (state.head + 1) % QUEUE;
    state.count -= 1;
    event.ok_or(SocketError::TimedOut)
}

/// Whether an interface has an address that reaches beyond its link: `conn_mgr`'s connectivity.
#[cfg(CONFIG_NET_CONNECTION_MANAGER)]
pub fn is_connected() -> bool {
    state().tracker.is_connected()
}

/// How many events were lost for want of room in the queue.
pub fn lost() -> u32 {
    state().lost
}
