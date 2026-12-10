//! MCUmgr, as Zephyr's: SMP requests answered by the image group (`CONFIG_MCUMGR_GRP_IMG`), the OS group
//! (`CONFIG_MCUMGR_GRP_OS`), and the file, settings, statistics and shell groups (`CONFIG_MCUMGR_GRP_FS`,
//! `_SETTINGS`, `_STAT`, `_SHELL`), over the console (`CONFIG_MCUMGR_TRANSPORT_UART`) or UDP
//! (`CONFIG_MCUMGR_TRANSPORT_UDP`). The image and OS handlers are `hermes_dfu::mgmt`'s, on the slots of
//! `hermes::dfu::mcuboot`, and the others `hermes_dfu::groups`'s; a request from either transport waits for one
//! from the other to finish.
//!
//! ```ignore
//! hermes::mcumgr::uart::serve();     // answers what comes in on the console, for ever
//! ```

#[cfg(CONFIG_MCUMGR_GRP_IMG)]
use crate::dfu::mcuboot;
use crate::sync::Locked;
use crate::time::Timeout;
use hermes_dfu::mgmt::{Action, Groups, Server};

mod groups;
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

struct State {
    server: Server,
    groups: groups::GroupsState,
}

static STATE: Locked<State> = Locked::new(State {
    server: Server::new(GROUPS, BUFFER),
    groups: groups::GroupsState::new(),
});

/// Answers one SMP packet into `response`, returning how long the answer is and what to do once it's sent.
/// An answer of nothing means the packet wasn't a request.
pub fn handle(request: &[u8], response: &mut [u8]) -> (usize, Action) {
    let mut state = STATE
        .lock(Timeout::Forever)
        .expect("only transports take it, and never twice");
    if let Some(header) = hermes_dfu::smp::Header::parse(request)
        && hermes_dfu::groups::is_ours(header.group)
    {
        return state.groups.handle(request, response);
    }
    #[cfg(CONFIG_MCUMGR_GRP_IMG)]
    {
        let Ok(mut pair) = mcuboot::pair() else {
            return (0, Action::None);
        };
        state.server.handle(&mut pair, request, response)
    }
    #[cfg(not(CONFIG_MCUMGR_GRP_IMG))]
    state.server.handle_os(request, response)
}

/// Does what an answer said to, once it's on its way.
pub(crate) fn after(action: Action) {
    if action == Action::Reset {
        // As Zephyr's os_mgmt does, so that the answer gets out first: the console's drained by the reset.
        crate::time::sleep(50);
        crate::boot::sys_reboot(crate::ResetKind::Warm);
    }
}
