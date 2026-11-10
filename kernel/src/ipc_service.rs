//! Zephyr's IPC service: instances, each a backend between this processor and another, and endpoints on them that
//! send messages and are called back with what comes, and when they're bound to the other end and aren't. See
//! docs/DESIGN.md §7.65.
//!
//! ```ignore
//! let instance = hermes::ipc_service::open_instance("ipc0")?;
//! let endpoint = instance.register_endpoint("ping", &RECEIVER)?;
//! // once RECEIVER.bound() has been called:
//! endpoint.send(b"hello")?;
//! ```
//!
//! The backends are Zephyr's ICMsg, `IPC_SERVICE_BACKEND_ICMSG`, one endpoint on a packet buffer each way, and
//! RPMsg on static virtio rings, `IPC_SERVICE_BACKEND_RPMSG`, several endpoints with the name service: what they
//! decide is `hermes_kcore::ipc_service`'s. Each instance is a devicetree node, its shared memory regions of it and
//! a mailbox, whose channels signal the other end; a thread of the service's looks at every open instance when its
//! mailbox is rung, or one of its endpoints is registered, and only then, and calls back from there, never with the
//! instance held, so an endpoint's callbacks can send.
//!
//! Not `hermes::ipc`, which is Hermes's own rendezvous between domains in one image.

use crate::mbox::MboxRef;
use crate::sync::{Locked, Semaphore};
use crate::time::Timeout;
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use hermes_drivers::bus::{Mmio, SetOnce};
#[cfg(CONFIG_IPC_SERVICE_BACKEND_ICMSG)]
use hermes_kcore::ipc_service::icmsg::{Icmsg, IcmsgError, Unbound};
#[cfg(CONFIG_IPC_SERVICE_BACKEND_ICMSG)]
use hermes_kcore::ipc_service::pbuf::{Config, Pbuf};
#[cfg(CONFIG_IPC_SERVICE_BACKEND_RPMSG)]
use hermes_kcore::ipc_service::rpmsg::{Event, Layout, Role, Rpmsg, RpmsgError, Step};

/// What an endpoint's user is told.
pub trait Receiver: Sync {
    /// It's bound to the other end, and can send.
    fn bound(&self) {}
    /// The other end's gone, or started again.
    fn unbound(&self) {}
    fn received(&self, data: &[u8]);
    fn error(&self, _message: &str) {}
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum IpcError {
    NoInstance,
    AlreadyOpen,
    NotOpen,
    /// Not bound yet, or the instance is busy.
    Busy,
    /// No room, for now.
    NoMemory,
    Invalid,
    NoData,
    TooLong,
    NoEndpoint,
    /// The other end wrote something that can't be, and the instance has stopped.
    Protocol,
}

impl IpcError {
    pub const fn errno(self) -> i32 {
        match self {
            Self::NoInstance => -19,
            Self::AlreadyOpen => -120,
            Self::NotOpen | Self::Busy => -16,
            Self::NoMemory => -12,
            Self::Invalid => -22,
            Self::NoData => -61,
            Self::TooLong => -90,
            Self::NoEndpoint => -2,
            Self::Protocol => -71,
        }
    }
}

#[cfg(CONFIG_IPC_SERVICE_BACKEND_ICMSG)]
impl From<IcmsgError> for IpcError {
    fn from(error: IcmsgError) -> Self {
        match error {
            IcmsgError::AlreadyOpen => Self::AlreadyOpen,
            IcmsgError::Busy => Self::Busy,
            IcmsgError::NoData => Self::NoData,
            IcmsgError::Pbuf(hermes_kcore::ipc_service::pbuf::PbufError::NoMem) => Self::NoMemory,
            IcmsgError::Pbuf(_) => Self::Invalid,
        }
    }
}

#[cfg(CONFIG_IPC_SERVICE_BACKEND_RPMSG)]
impl From<RpmsgError> for IpcError {
    fn from(error: RpmsgError) -> Self {
        match error {
            RpmsgError::NoMemory | RpmsgError::NoBuffer => Self::NoMemory,
            RpmsgError::NotReady | RpmsgError::NotBound => Self::Busy,
            RpmsgError::TooLong => Self::TooLong,
            RpmsgError::NoEndpoint => Self::NoEndpoint,
            RpmsgError::BadName => Self::Invalid,
            RpmsgError::Corrupt => Self::Protocol,
        }
    }
}

#[cfg(CONFIG_IPC_SERVICE_BACKEND_RPMSG)]
const ENDPOINTS: usize = hermes_config::IPC_SERVICE_BACKEND_RPMSG_NUM_ENDPOINTS_PER_INSTANCE as usize;
/// The largest message the thread takes in at once.
const RX_BUFFER: usize = 1024;
/// How long a send waits for the other end to make room.
const SEND_WAIT_MS: u64 = 1000;

/// How an instance is made, from its devicetree node.
pub enum Backend {
    #[cfg(CONFIG_IPC_SERVICE_BACKEND_ICMSG)]
    Icmsg {
        tx: (usize, usize),
        rx: (usize, usize),
        dcache_alignment: usize,
        unbound: Unbound,
    },
    #[cfg(CONFIG_IPC_SERVICE_BACKEND_RPMSG)]
    Rpmsg {
        role: Role,
        region: (usize, usize),
        buffer_size: usize,
        device_address: u64,
    },
}

// Each instance's is in a static, where it's as big as its biggest anyway.
#[allow(clippy::large_enum_variant)]
enum State {
    Closed,
    #[cfg(CONFIG_IPC_SERVICE_BACKEND_ICMSG)]
    Icmsg {
        icmsg: Icmsg,
        receiver: Option<&'static dyn Receiver>,
    },
    #[cfg(CONFIG_IPC_SERVICE_BACKEND_RPMSG)]
    Rpmsg {
        rpmsg: Rpmsg<ENDPOINTS>,
        receivers: [Option<&'static dyn Receiver>; ENDPOINTS],
    },
}

/// An instance: a devicetree node of one of the backends.
pub struct Instance {
    path: &'static str,
    mbox_path: &'static str,
    tx_channel: u32,
    rx_channel: u32,
    backend: Backend,
    state: Locked<State>,
    mbox: SetOnce<MboxRef>,
    /// The other end wrote something that can't be: it's stopped.
    broken: AtomicBool,
}

/// What's read and written: the shared memory, at its addresses, a word at a time.
fn memory() -> Mmio {
    Mmio(0)
}

impl Instance {
    pub const fn new(
        path: &'static str,
        mbox_path: &'static str,
        tx_channel: u32,
        rx_channel: u32,
        backend: Backend,
    ) -> Self {
        Self {
            path,
            mbox_path,
            tx_channel,
            rx_channel,
            backend,
            state: Locked::new(State::Closed),
            mbox: SetOnce::new(),
            broken: AtomicBool::new(false),
        }
    }

    pub fn path(&self) -> &'static str {
        self.path
    }

    fn notify(&self) {
        if let Some(mbox) = self.mbox.get() {
            // Nobody at the other end yet is fine: it signals when it comes.
            let _ = mbox.send(self.tx_channel, &[]);
        }
    }

    fn open(&'static self) -> Result<(), IpcError> {
        let mbox = crate::mbox::get_ref(self.mbox_path).ok_or(IpcError::NoInstance)?;
        let mut state = self.state.lock(Timeout::Forever).map_err(|_| IpcError::Busy)?;
        if !matches!(*state, State::Closed) {
            return Err(IpcError::AlreadyOpen);
        }
        *state = match self.backend {
            #[cfg(CONFIG_IPC_SERVICE_BACKEND_ICMSG)]
            Backend::Icmsg {
                tx,
                rx,
                dcache_alignment,
                unbound,
            } => {
                let shake = unbound != Unbound::Disable;
                let tx = Config::new(tx.0, tx.1, dcache_alignment, shake).map_err(|_| IpcError::Invalid)?;
                let rx = Config::new(rx.0, rx.1, dcache_alignment, shake).map_err(|_| IpcError::Invalid)?;
                State::Icmsg {
                    icmsg: Icmsg::new(Pbuf::new(tx), Pbuf::new(rx), unbound),
                    receiver: None,
                }
            }
            #[cfg(CONFIG_IPC_SERVICE_BACKEND_RPMSG)]
            Backend::Rpmsg {
                role,
                region,
                buffer_size,
                device_address,
            } => {
                let layout = Layout::new(
                    region.0,
                    region.1,
                    buffer_size,
                    hermes_config::IPC_SERVICE_STATIC_VRINGS_MEM_ALIGNMENT as usize,
                )?;
                if buffer_size > RX_BUFFER {
                    return Err(IpcError::Invalid);
                }
                let mut rpmsg = Rpmsg::new(role, layout, region.0, device_address);
                if role == Role::Host {
                    rpmsg.start(&mut memory())?;
                }
                State::Rpmsg {
                    rpmsg,
                    receivers: [None; ENDPOINTS],
                }
            }
        };
        drop(state);
        self.mbox.set(mbox);
        let _ = mbox.register_callback(self.rx_channel, Some((signalled, 0)));
        let _ = mbox.set_enabled(self.rx_channel, true);
        register(self);
        // As OpenAMP's remote does, wait for the host to have set its rings up.
        #[cfg(CONFIG_IPC_SERVICE_BACKEND_RPMSG)]
        if let Backend::Rpmsg { role: Role::Remote, .. } = self.backend {
            loop {
                let mut state = self.state.lock(Timeout::Forever).map_err(|_| IpcError::Busy)?;
                if let State::Rpmsg { rpmsg, .. } = &mut *state {
                    match rpmsg.start(&mut memory()) {
                        Ok(()) => break,
                        Err(RpmsgError::NotReady) => {}
                        Err(error) => return Err(error.into()),
                    }
                }
                drop(state);
                crate::time::sleep(10);
            }
        }
        self.notify();
        Ok(())
    }

    /// Registers an endpoint called `name`, whose user is `receiver`.
    pub fn register_endpoint(&'static self, name: &str, receiver: &'static dyn Receiver) -> Result<Endpoint, IpcError> {
        if self.broken.load(Ordering::Acquire) {
            return Err(IpcError::Protocol);
        }
        let mut state = self.state.lock(Timeout::Forever).map_err(|_| IpcError::Busy)?;
        let (slot, bound) = match &mut *state {
            State::Closed => return Err(IpcError::NotOpen),
            #[cfg(CONFIG_IPC_SERVICE_BACKEND_ICMSG)]
            State::Icmsg { icmsg, receiver: slot } => {
                if slot.is_some() {
                    return Err(IpcError::AlreadyOpen);
                }
                icmsg.open(&mut memory())?;
                *slot = Some(receiver);
                (0, false)
            }
            #[cfg(CONFIG_IPC_SERVICE_BACKEND_RPMSG)]
            State::Rpmsg { rpmsg, receivers } => {
                if name.is_empty() {
                    return Err(IpcError::Invalid);
                }
                let (slot, _) = rpmsg.register(&mut memory(), name)?;
                receivers[slot] = Some(receiver);
                (slot, rpmsg.is_bound(slot))
            }
        };
        drop(state);
        let _ = name;
        self.notify();
        if bound {
            receiver.bound();
        }
        wake();
        Ok(Endpoint { instance: self, slot })
    }

    /// Takes in what's come, and tells the endpoints, one thing at a time, with the instance let go of between.
    fn service(&'static self, buffer: &mut [u8]) {
        if self.broken.load(Ordering::Acquire) {
            return;
        }
        loop {
            let Ok(mut state) = self.state.lock(Timeout::Forever) else {
                return;
            };
            match &mut *state {
                State::Closed => return,
                #[cfg(CONFIG_IPC_SERVICE_BACKEND_ICMSG)]
                State::Icmsg { icmsg, receiver } => {
                    // ICMsg takes no more than this: a longer message is left where it is, as Zephyr's is.
                    let limit = buffer.len().min(hermes_config::PBUF_RX_READ_BUF_SIZE as usize);
                    let outcome = icmsg.process(&mut memory(), &mut buffer[..limit]);
                    let receiver = *receiver;
                    drop(state);
                    if outcome.notify {
                        self.notify();
                    }
                    if let Some(receiver) = receiver {
                        if outcome.bound {
                            receiver.bound();
                        }
                        if outcome.unbound {
                            receiver.unbound();
                        }
                        if let Some(len) = outcome.received {
                            receiver.received(&buffer[..len]);
                        }
                    }
                    if !outcome.rerun {
                        return;
                    }
                }
                #[cfg(CONFIG_IPC_SERVICE_BACKEND_RPMSG)]
                State::Rpmsg { rpmsg, receivers } => {
                    let step = rpmsg.step(&mut memory(), buffer);
                    let receivers = *receivers;
                    drop(state);
                    match step {
                        Ok(Step::Idle) | Err(RpmsgError::NotReady) => return,
                        Ok(Step::Took { event, notify }) => {
                            if notify {
                                self.notify();
                            }
                            match event {
                                Some(Event::Bound(slot)) => {
                                    if let Some(receiver) = receivers[slot] {
                                        receiver.bound();
                                    }
                                }
                                Some(Event::Received(slot, len)) => {
                                    if let Some(receiver) = receivers[slot] {
                                        receiver.received(&buffer[..len]);
                                    }
                                }
                                None => {}
                            }
                        }
                        Err(_) => {
                            // What the other machine wrote can't be: nothing more's read from it.
                            self.broken.store(true, Ordering::Release);
                            for receiver in receivers.iter().flatten() {
                                receiver.error("the other end's rings are corrupt");
                            }
                            return;
                        }
                    }
                }
            }
        }
    }
}

/// An endpoint, registered.
#[derive(Clone, Copy)]
pub struct Endpoint {
    instance: &'static Instance,
    /// Which of the instance's endpoints: ICMsg has only the one.
    #[cfg_attr(not(CONFIG_IPC_SERVICE_BACKEND_RPMSG), allow(dead_code))]
    slot: usize,
}

impl Endpoint {
    /// Sends a message, once bound: its length. It waits a while for room, if the other end's behind.
    pub fn send(&self, data: &[u8]) -> Result<usize, IpcError> {
        let instance = self.instance;
        if instance.broken.load(Ordering::Acquire) {
            return Err(IpcError::Protocol);
        }
        let deadline = crate::time::uptime_millis() + SEND_WAIT_MS;
        loop {
            let mut state = instance.state.lock(Timeout::Forever).map_err(|_| IpcError::Busy)?;
            let sent: Result<usize, IpcError> = match &mut *state {
                State::Closed => Err(IpcError::NotOpen),
                #[cfg(CONFIG_IPC_SERVICE_BACKEND_ICMSG)]
                State::Icmsg { icmsg, .. } => icmsg.send(&mut memory(), data).map_err(IpcError::from),
                #[cfg(CONFIG_IPC_SERVICE_BACKEND_RPMSG)]
                State::Rpmsg { rpmsg, .. } => {
                    if data.is_empty() {
                        Err(IpcError::NoData)
                    } else {
                        rpmsg.send(&mut memory(), self.slot, data).map_err(IpcError::from)
                    }
                }
            };
            drop(state);
            match sent {
                Ok(length) => {
                    instance.notify();
                    return Ok(length);
                }
                Err(IpcError::NoMemory) if crate::time::uptime_millis() < deadline => {
                    // The other end may be waiting to be told to make room.
                    instance.notify();
                    crate::time::sleep(1);
                }
                Err(error) => return Err(error),
            }
        }
    }

    /// The most a message can carry.
    pub fn tx_buffer_size(&self) -> usize {
        let Ok(state) = self.instance.state.lock(Timeout::Forever) else {
            return 0;
        };
        match &*state {
            State::Closed => 0,
            #[cfg(CONFIG_IPC_SERVICE_BACKEND_ICMSG)]
            State::Icmsg { icmsg, .. } => icmsg.tx.config.len - 8,
            #[cfg(CONFIG_IPC_SERVICE_BACKEND_RPMSG)]
            State::Rpmsg { rpmsg, .. } => rpmsg.mtu(),
        }
    }
}

/// Opens the instance with this devicetree label or path: Zephyr's `ipc_service_open_instance`. A remote of RPMsg
/// waits here for the host to have set up the rings, as OpenAMP's does.
pub fn open_instance(name: &str) -> Result<&'static Instance, IpcError> {
    let device = crate::device::get(name).ok_or(IpcError::NoInstance)?;
    let instance = *device.api::<&'static Instance>().ok_or(IpcError::NoInstance)?;
    instance.open()?;
    Ok(instance)
}

const INSTANCES: usize = 4;
static OPEN: [SetOnce<Instance>; INSTANCES] = [const { SetOnce::new() }; INSTANCES];
static OPENED: AtomicUsize = AtomicUsize::new(0);
static WORK: Semaphore = Semaphore::new(0, 1);
static STARTED: AtomicBool = AtomicBool::new(false);

fn register(instance: &'static Instance) {
    let index = OPENED.fetch_add(1, Ordering::AcqRel);
    if let Some(slot) = OPEN.get(index) {
        slot.set(instance);
    }
    if !STARTED.swap(true, Ordering::AcqRel) {
        THREAD.start();
    }
}

/// The mailbox's callback, perhaps in an interrupt handler.
fn signalled(_arg: usize, _channel: u32) {
    WORK.give();
}

fn wake() {
    WORK.give();
}

fn run() {
    let mut buffer = [0u8; RX_BUFFER];
    loop {
        // Only when signalled, as Zephyr's backends: a lost signal is lost, not made up for by looking anyway.
        let _ = WORK.take(Timeout::Forever);
        for slot in OPEN.iter() {
            if let Some(instance) = slot.get() {
                instance.service(&mut buffer);
            }
        }
    }
}

crate::thread!(
    THREAD,
    stack = hermes_config::IPC_SERVICE_THREAD_STACK_SIZE as usize,
    priority = 6,
    run
);

#[cfg(CONFIG_IPC_SERVICE_BACKEND_ICMSG)]
macro_rules! define_icmsg {
    ($node:ident) => {
        pub mod $node {
            use super::*;
            use hermes_dt::nodes::$node as node;

            pub static INSTANCE: Instance = Instance::new(
                node::PATH,
                node::MBOX::PATH,
                node::TX_CHANNEL,
                node::RX_CHANNEL,
                Backend::Icmsg {
                    tx: (node::TX_REGION::REG_ADDR, node::TX_REGION::REG_SIZE),
                    rx: (node::RX_REGION::REG_ADDR, node::RX_REGION::REG_SIZE),
                    dcache_alignment: node::DCACHE_ALIGNMENT as usize,
                    unbound: Unbound::from_name(node::UNBOUND),
                },
            );
            static API: &'static Instance = &INSTANCE;

            hermes_kcore::device_define!(pub DEVICE, node = hermes_dt::nodes::$node, level = PostKernel, api = &API);
        }
    };
}

#[cfg(CONFIG_IPC_SERVICE_BACKEND_ICMSG)]
hermes_dt::dt_foreach_okay_zephyr_ipc_icmsg!(define_icmsg);

#[cfg(CONFIG_IPC_SERVICE_BACKEND_RPMSG)]
macro_rules! define_rpmsg {
    ($node:ident) => {
        pub mod $node {
            use super::*;
            use hermes_dt::nodes::$node as node;

            pub static INSTANCE: Instance = Instance::new(
                node::PATH,
                node::MBOX::PATH,
                node::TX_CHANNEL,
                node::RX_CHANNEL,
                Backend::Rpmsg {
                    role: Role::from_name(node::ROLE),
                    region: (node::MEMORY_REGION::REG_ADDR, node::MEMORY_REGION::REG_SIZE),
                    buffer_size: node::ZEPHYR_BUFFER_SIZE as usize,
                    device_address: node::HERMES_DEVICE_ADDRESS as u64,
                },
            );
            static API: &'static Instance = &INSTANCE;

            hermes_kcore::device_define!(pub DEVICE, node = hermes_dt::nodes::$node, level = PostKernel, api = &API);
        }
    };
}

#[cfg(CONFIG_IPC_SERVICE_BACKEND_RPMSG)]
hermes_dt::dt_foreach_okay_zephyr_ipc_openamp_static_vrings!(define_rpmsg);
