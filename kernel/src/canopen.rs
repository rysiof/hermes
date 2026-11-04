//! CANopen on a CAN controller: a node whose dictionary is its EDS, as CiA 301 has it. The machines are
//! in `kcore::can::canopen`; this is the controller, the clock, and storing the dictionary through the
//! settings subsystem, with `CONFIG_CANOPEN_STORAGE`.
//!
//! A node belongs to the thread that polls it. Its frames wait in an `Inbox`, which a controller's filter
//! fills from an interrupt, and what it sends goes as `poll` finds it.
//!
//! ```ignore
//! static INBOX: Inbox = Inbox::new();
//! let mut node: Node = Node::new(&INBOX, can);
//! node.open(include_str!("node.eds"), 5, Options::DEFAULT)?;
//! node.start()?;                                    // what's stored, then its boot-up message
//! loop {
//!     node.poll(100, &mut |node, event| {           // NMT, SDO, PDOs, SYNC, heartbeats, EMCY
//!         if event == Event::Rpdo(0) { node.write(0x6000, 1, &[1], uptime_millis()).ok(); }
//!     })?;
//! }
//! ```
//!
//! Stored, a value is a setting `canopen/iiii/ss` of its bytes, for each writable value in the area
//! 0x1010's subindex says that isn't its default, and domains never, as they're data and not parameters.
//! A reset puts back the defaults and then what's stored, before the node says it's booted again.

use crate::can::{CanError, Filter, FilterId, Frame, Id};
use crate::sync::MsgQueue;
use crate::time::{Timeout, uptime_millis};
use hermes_drivers::can::CanRef;
pub use hermes_kcore::can::canopen::od::{Abort, DataType};
pub use hermes_kcore::can::canopen::{Event, Msg, NmtState, NodeError, Options, Reset, area};

/// The node of `kcore`, as the application sees it from `poll`.
pub type Core<const E: usize, const B: usize, const S: usize> = hermes_kcore::can::canopen::Node<E, B, S>;

/// What can go wrong.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Error {
    Can(CanError),
    Node(NodeError),
}

impl From<CanError> for Error {
    fn from(error: CanError) -> Self {
        Self::Can(error)
    }
}

/// Where a node's frames wait for it. It has to be a static, as a controller's filter gets a plain function
/// and a word.
pub struct Inbox {
    frames: MsgQueue<Msg, 64>,
}

impl Inbox {
    pub const fn new() -> Self {
        Self {
            frames: MsgQueue::new(),
        }
    }
}

impl Default for Inbox {
    fn default() -> Self {
        Self::new()
    }
}

fn on_frame(frame: &Frame, inbox: usize) {
    // SAFETY: `open` put a `&'static Inbox` there.
    let inbox = unsafe { &*(inbox as *const Inbox) };
    let Id::Standard(id) = frame.id() else {
        return;
    };
    if frame.is_fd() || frame.len() > 8 {
        return;
    }
    let msg = Msg {
        rtr: frame.is_remote(),
        ..Msg::new(id, frame.bytes())
    };
    // Full, it's lost, as on a bus whose controller can't keep up.
    let _ = inbox.frames.put(msg, Timeout::NoWait);
}

/// A CANopen node on a controller, with `E` values in `B` bytes and SDO transfers of up to `S`: about
/// 3 KiB of dictionary and 1 KiB of SDO buffer by default, on the stack of whatever thread has it.
pub struct Node<const E: usize = 160, const B: usize = 2048, const S: usize = 1024> {
    inbox: &'static Inbox,
    can: CanRef,
    filter: Option<FilterId>,
    core: Core<E, B, S>,
}

impl<const E: usize, const B: usize, const S: usize> Drop for Node<E, B, S> {
    fn drop(&mut self) {
        if let Some(filter) = self.filter {
            let _ = self.can.remove_rx_filter(filter);
        }
    }
}

#[cfg(CONFIG_CANOPEN_STORAGE)]
mod storage {
    use super::{Core, DataType};
    use crate::settings;

    /// `canopen/iiii/ss`, in hexadecimal.
    pub fn key(index: u16, sub: u8, out: &mut [u8; 15]) -> &str {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        out[..8].copy_from_slice(b"canopen/");
        for (at, shift) in [12, 8, 4, 0].into_iter().enumerate() {
            out[8 + at] = HEX[usize::from(index >> shift & 0xf)];
        }
        out[12] = b'/';
        out[13] = HEX[usize::from(sub >> 4)];
        out[14] = HEX[usize::from(sub & 0xf)];
        core::str::from_utf8(out).unwrap_or("canopen")
    }

    fn kept<const E: usize, const B: usize, const S: usize>(core: &Core<E, B, S>, at: usize) -> bool {
        let entry = core.od.entry(at);
        entry.access.writable() && entry.kind != DataType::Domain
    }

    /// What's in `range` and not its default, saved; what is, forgotten.
    pub fn store<const E: usize, const B: usize, const S: usize>(
        core: &Core<E, B, S>,
        range: core::ops::RangeInclusive<u16>,
    ) -> Result<(), settings::SettingsError> {
        let mut name = [0; 15];
        let mut default = [0; 256];
        for at in 0..core.od.entries().len() {
            let entry = *core.od.entry(at);
            if !range.contains(&entry.index) || !kept(core, at) {
                continue;
            }
            let key = key(entry.index, entry.sub, &mut name);
            let value = core.od.bytes(at);
            let length = core.od.default_of(entry.index, entry.sub, &mut default);
            if length.is_some_and(|length| &default[..length] == value) {
                settings::delete(key)?;
            } else {
                settings::save_one(key, value)?;
            }
        }
        Ok(())
    }

    /// Every value in `range` forgotten, so that its default comes back at the next reset.
    pub fn restore<const E: usize, const B: usize, const S: usize>(
        core: &Core<E, B, S>,
        range: core::ops::RangeInclusive<u16>,
    ) -> Result<(), settings::SettingsError> {
        let mut name = [0; 15];
        for at in 0..core.od.entries().len() {
            let entry = *core.od.entry(at);
            if range.contains(&entry.index) && kept(core, at) {
                settings::delete(key(entry.index, entry.sub, &mut name))?;
            }
        }
        Ok(())
    }

    /// What's stored for `range`, put back. A value that no longer fits its entry is passed over.
    pub fn load<const E: usize, const B: usize, const S: usize>(
        core: &mut Core<E, B, S>,
        range: core::ops::RangeInclusive<u16>,
    ) {
        let mut name = [0; 15];
        let mut value = [0; 256];
        for at in 0..core.od.entries().len() {
            let entry = *core.od.entry(at);
            if !range.contains(&entry.index) || !kept(core, at) {
                continue;
            }
            if let Ok(length) = settings::read_one(key(entry.index, entry.sub, &mut name), &mut value)
                && core.od.check_value(at, &value[..length]).is_ok()
            {
                core.od.set(at, &value[..length]);
            }
        }
    }
}

impl<const E: usize, const B: usize, const S: usize> Node<E, B, S> {
    /// A node on a controller that's going or about to be, with nothing in it until `open`. It's made empty
    /// and then filled where it is, as it's several KiB to move about.
    pub fn new(inbox: &'static Inbox, can: CanRef) -> Self {
        Self {
            inbox,
            can,
            filter: None,
            core: Core::new(),
        }
    }

    /// Takes on its EDS and ID, and starts taking frames. With `CONFIG_CANOPEN_STORAGE`, `options.storage`
    /// says whether 0x1010 and 0x1011 work, and the settings subsystem has to have a backend by `start`.
    pub fn open(&mut self, eds: &'static str, id: u8, options: Options) -> Result<(), Error> {
        let options = Options {
            storage: options.storage && cfg!(CONFIG_CANOPEN_STORAGE),
            ..options
        };
        self.core.load(eds, id, options).map_err(Error::Node)?;
        while self.inbox.frames.get(Timeout::NoWait).is_ok() {}
        if self.filter.is_none() {
            let inbox = core::ptr::from_ref(self.inbox) as usize;
            self.filter = Some(self.can.add_rx_filter(Filter::all_standard(), on_frame, inbox)?);
        }
        Ok(())
    }

    /// The node in `kcore`, for its dictionary and what the application does with it.
    pub fn core(&mut self) -> &mut Core<E, B, S> {
        &mut self.core
    }

    pub fn state(&self) -> NmtState {
        self.core.state()
    }

    /// What's stored put back, then its boot-up message: pre-operational, for a master to start.
    pub fn start(&mut self) -> Result<(), Error> {
        #[cfg(CONFIG_CANOPEN_STORAGE)]
        storage::load(&mut self.core, Reset::Node.indices());
        self.core.boot(uptime_millis());
        self.flush()
    }

    fn flush(&mut self) -> Result<(), Error> {
        while let Some(msg) = self.core.take_frame() {
            let frame = if msg.rtr {
                Frame::remote(Id::Standard(msg.id), msg.len)?
            } else {
                Frame::data(Id::Standard(msg.id), msg.bytes())?
            };
            self.can.send(&frame)?;
        }
        Ok(())
    }

    /// Takes what's come, for up to `wait_ms` or until something's due, and does what's due. What the
    /// application hears of goes to `on_event`, with the node to act on it; storing and resets are done
    /// here before it hears of them.
    pub fn poll(&mut self, wait_ms: u64, on_event: &mut dyn FnMut(&mut Core<E, B, S>, Event)) -> Result<(), Error> {
        let now = uptime_millis();
        let wait_ms = match self.core.deadline() {
            Some(deadline) => wait_ms.min(deadline.saturating_sub(now)),
            None => wait_ms,
        };
        let wait = if wait_ms == 0 {
            Timeout::NoWait
        } else {
            Timeout::from_millis(wait_ms)
        };
        if let Ok(msg) = self.inbox.frames.get(wait) {
            self.core.on_frame(&msg, uptime_millis());
            self.handle(on_event)?;
            // And anything else that's come meanwhile.
            while let Ok(msg) = self.inbox.frames.get(Timeout::NoWait) {
                self.core.on_frame(&msg, uptime_millis());
                self.handle(on_event)?;
            }
        }
        self.core.poll(uptime_millis());
        self.handle(on_event)
    }

    fn handle(&mut self, on_event: &mut dyn FnMut(&mut Core<E, B, S>, Event)) -> Result<(), Error> {
        while let Some(event) = self.core.next_event() {
            match event {
                Event::Store(sub) => {
                    #[cfg(CONFIG_CANOPEN_STORAGE)]
                    let result = storage::store(&self.core, area(sub)).map_err(|_| ());
                    #[cfg(not(CONFIG_CANOPEN_STORAGE))]
                    let result = {
                        let _ = sub;
                        Err(())
                    };
                    self.core.stored(result);
                }
                Event::Restore(sub) => {
                    #[cfg(CONFIG_CANOPEN_STORAGE)]
                    let result = storage::restore(&self.core, area(sub)).map_err(|_| ());
                    #[cfg(not(CONFIG_CANOPEN_STORAGE))]
                    let result = {
                        let _ = sub;
                        Err(())
                    };
                    self.core.stored(result);
                }
                Event::Reset(reset) => {
                    // The application hears of it with the defaults back, and then what's stored is too.
                    on_event(&mut self.core, event);
                    #[cfg(CONFIG_CANOPEN_STORAGE)]
                    storage::load(&mut self.core, reset.indices());
                    #[cfg(not(CONFIG_CANOPEN_STORAGE))]
                    let _ = reset;
                    self.core.boot(uptime_millis());
                    continue;
                }
                _ => {}
            }
            on_event(&mut self.core, event);
        }
        self.flush()
    }
}
