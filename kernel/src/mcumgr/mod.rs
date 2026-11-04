//! MCUmgr, as Zephyr's: SMP requests answered by the image group (`CONFIG_MCUMGR_GRP_IMG`) and the OS group
//! (`CONFIG_MCUMGR_GRP_OS`), over the console (`CONFIG_MCUMGR_TRANSPORT_UART`) or UDP
//! (`CONFIG_MCUMGR_TRANSPORT_UDP`). The handlers are `hermes_dfu::mgmt`'s, on the slots of
//! `hermes::dfu::mcuboot`; a request from either transport waits for one from the other to finish.
//!
//! ```ignore
//! hermes::mcumgr::uart::serve();     // answers what comes in on the console, for ever
//! ```

use crate::dfu::mcuboot;
use crate::sync::Locked;
use crate::time::Timeout;
use hermes_dfu::mgmt::{Action, Groups, Server};

#[cfg(CONFIG_MCUMGR_TRANSPORT_UART)]
pub mod uart;
#[cfg(CONFIG_MCUMGR_TRANSPORT_UDP)]
pub mod udp;

/// The largest request, and the largest answer: `CONFIG_MCUMGR_TRANSPORT_NETBUF_SIZE`.
pub const BUFFER: usize = hermes_config::MCUMGR_TRANSPORT_NETBUF_SIZE as usize;

const GROUPS: Groups = Groups {
    os: cfg!(CONFIG_MCUMGR_GRP_OS),
    image: cfg!(CONFIG_MCUMGR_GRP_IMG),
};

static SERVER: Locked<Server> = Locked::new(Server::new(GROUPS, BUFFER));

/// Answers one SMP packet into `response`, returning how long the answer is and what to do once it's sent.
/// An answer of nothing means the packet wasn't a request.
pub fn handle(request: &[u8], response: &mut [u8]) -> (usize, Action) {
    let Ok(mut pair) = mcuboot::pair() else {
        return (0, Action::None);
    };
    let mut server = SERVER
        .lock(Timeout::Forever)
        .expect("only transports take it, and never twice");
    server.handle(&mut pair, request, response)
}

/// Does what an answer said to, once it's on its way.
pub(crate) fn after(action: Action) {
    if action == Action::Reset {
        // As Zephyr's os_mgmt does, so that the answer gets out first: the console's drained by the reset.
        crate::time::sleep(50);
        crate::boot::sys_reboot(crate::ResetKind::Warm);
    }
}
