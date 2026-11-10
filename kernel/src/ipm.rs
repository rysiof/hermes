//! Inter-processor mailboxes, Zephyr's IPM class: send a message, with an ID, to the other processor, and be
//! called back with what it sends. The one that's here is Zephyr's `ipm_ivshmem`, `IPM_IVSHMEM`, on an ivshmem
//! doorbell between two machines: a message is a ring of vector 0 of the peer whose ID it's sent with, and carries
//! no data; each ring here calls back with ID 0, from a thread of its own. See docs/DESIGN.md §7.65.
//!
//! ```ignore
//! let ipm = hermes::ipm::get("ipm_ivshmem0").unwrap();
//! ipm.register_callback(Some((received, 0)));
//! ipm.send(false, peer_id, &[])?;
//! ```

/// Why a message couldn't be sent.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum IpmError {
    /// More data than a message carries, or an ID beyond the largest.
    Invalid,
    /// The device isn't there, or isn't started.
    NoDevice,
}

impl IpmError {
    pub const fn errno(self) -> i32 {
        match self {
            Self::Invalid => -22,
            Self::NoDevice => -19,
        }
    }
}

/// What's called for each message that comes: its argument, the message's ID and its data.
pub type IpmCallback = (fn(usize, u32, &[u8]), usize);

/// An IPM device. A device of this class has `&'static dyn Ipm` as its `api`.
pub trait Ipm: Sync {
    /// Sends a message to `id`. With `wait`, returns once the other end has it, where the device can say.
    fn send(&self, wait: bool, id: u32, data: &[u8]) -> Result<(), IpmError>;
    fn register_callback(&self, callback: Option<IpmCallback>);
    /// The most data a message carries.
    fn max_data_size(&self) -> usize;
    /// The largest ID.
    fn max_id(&self) -> u32;
    fn set_enabled(&self, enabled: bool) -> Result<(), IpmError>;
}

pub type IpmRef = &'static dyn Ipm;

/// The IPM with this devicetree label or path, if it's started.
pub fn get(name: &str) -> Option<IpmRef> {
    let device = crate::device::get(name)?;
    device.is_ready().then(|| device.api::<IpmRef>().copied())?
}

#[cfg(CONFIG_IPM_IVSHMEM)]
mod ivshmem {
    use super::*;
    use crate::ivshmem::Ivshmem;
    use crate::poll::{PollEvent, PollSignal};
    use crate::time::Timeout;
    use core::sync::atomic::{AtomicBool, Ordering};
    use hermes_drivers::bus::{IrqCell, SetOnce};

    /// The vector IPM rings and is rung on, as Zephyr's.
    const VECTOR: u16 = 0;

    pub struct IvshmemIpm {
        ivshmem: SetOnce<Ivshmem>,
        signal: PollSignal,
        callback: IrqCell<Option<IpmCallback>>,
        enabled: AtomicBool,
    }

    impl IvshmemIpm {
        pub const fn new() -> Self {
            Self {
                ivshmem: SetOnce::new(),
                signal: PollSignal::new(),
                callback: IrqCell::new(None),
                enabled: AtomicBool::new(true),
            }
        }

        pub fn start(&'static self, path: &str) -> Result<(), i32> {
            let device = crate::device::get(path).ok_or(-19)?;
            let ivshmem = *device
                .api::<&'static Ivshmem>()
                .filter(|_| device.is_ready())
                .ok_or(-19)?;
            crate::ivshmem::register_handler(ivshmem, &self.signal, VECTOR).map_err(|error| error.errno())?;
            self.ivshmem.set(ivshmem);
            Ok(())
        }

        /// Zephyr's event loop: each ring of vector 0 is a call of the callback, with ID 0 and no data.
        pub fn event_loop(&'static self) -> ! {
            loop {
                let mut events = [PollEvent::signal(&self.signal)];
                if crate::poll::poll(&mut events, Timeout::Forever).unwrap_or(0) == 0 {
                    continue;
                }
                self.signal.reset();
                if !self.enabled.load(Ordering::Acquire) {
                    continue;
                }
                if let Some((callback, arg)) = self.callback.with(|callback| *callback) {
                    callback(arg, 0, &[]);
                }
            }
        }
    }

    impl Ipm for IvshmemIpm {
        fn send(&self, _wait: bool, id: u32, data: &[u8]) -> Result<(), IpmError> {
            if !data.is_empty() {
                return Err(IpmError::Invalid);
            }
            let ivshmem = self.ivshmem.get().ok_or(IpmError::NoDevice)?;
            ivshmem.int_peer(id, VECTOR).map_err(|_| IpmError::Invalid)
        }

        fn register_callback(&self, callback: Option<IpmCallback>) {
            self.callback.with(|slot| *slot = callback);
        }

        fn max_data_size(&self) -> usize {
            0
        }

        fn max_id(&self) -> u32 {
            hermes_kcore::ivshmem::MAX_PEER
        }

        fn set_enabled(&self, enabled: bool) -> Result<(), IpmError> {
            self.enabled.store(enabled, Ordering::Release);
            Ok(())
        }
    }

    macro_rules! define_ipm {
        ($node:ident) => {
            pub mod $node {
                use super::*;
                use hermes_dt::nodes::$node as node;
                use hermes_kcore::device::Device;

                pub static IPM: IvshmemIpm = IvshmemIpm::new();
                static API: IpmRef = &IPM;

                fn run() {
                    IPM.event_loop();
                }

                crate::thread!(
                    THREAD,
                    stack = hermes_config::IPM_IVSHMEM_EVENT_LOOP_STACK_SIZE as usize,
                    priority = hermes_config::IPM_IVSHMEM_EVENT_LOOP_PRIO as u8,
                    run
                );

                fn init(_device: &'static Device) -> Result<(), i32> {
                    IPM.start(node::IVSHMEM::PATH)?;
                    THREAD.start();
                    Ok(())
                }

                hermes_kcore::device_define!(
                    pub DEVICE,
                    node = hermes_dt::nodes::$node,
                    level = PostKernel,
                    init = init,
                    api = &API,
                );
            }
        };
    }

    hermes_dt::dt_foreach_okay_linaro_ivshmem_ipm!(define_ipm);
}
