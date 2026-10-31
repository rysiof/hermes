//! A virtio network interface. Zephyr has no equivalent in mainline.

use super::{Ethernet, EthernetError};
use crate::virtio::{DmaBlock, Memory, Transport, TryLock, find};
use core::sync::atomic::{AtomicU8, AtomicU32, Ordering::Relaxed};
use hermes_kcore::virtio::net::{FrameError, MEMORY, VirtioNet};
use hermes_kcore::virtio::{DEVICE_NET, VirtioError};

/// A device, or nothing if it isn't there.
pub struct VirtioEthernet {
    net: TryLock<Option<VirtioNet<Transport, Memory>>>,
    /// Its address never changes, and shouldn't have to wait for whoever's using the device.
    mac_low: AtomicU32,
    mac_high: AtomicU32,
    /// What the link last was: 0 unknown, or down, 1 up.
    link: AtomicU8,
}

impl VirtioEthernet {
    pub const fn new() -> Self {
        Self {
            net: TryLock::new(None),
            mac_low: AtomicU32::new(0),
            mac_high: AtomicU32::new(0),
            link: AtomicU8::new(0),
        }
    }

    fn start(&self, block: &'static DmaBlock<MEMORY>) -> Result<(), VirtioError> {
        let net = VirtioNet::new(find(DEVICE_NET)?, block.memory())?;
        let mac = net.mac();
        self.mac_low
            .store(u32::from_le_bytes([mac[0], mac[1], mac[2], mac[3]]), Relaxed);
        self.mac_high.store(u32::from_le_bytes([mac[4], mac[5], 0, 0]), Relaxed);
        self.link.store(u8::from(net.link_up()), Relaxed);
        *self.net.try_lock().ok_or(VirtioError::Full)? = Some(net);
        Ok(())
    }
}

impl Default for VirtioEthernet {
    fn default() -> Self {
        Self::new()
    }
}

impl From<FrameError> for EthernetError {
    fn from(error: FrameError) -> Self {
        match error {
            FrameError::BadLength => Self::BadLength,
            FrameError::TooSmall => Self::TooSmall,
            FrameError::Full => Self::Busy,
            FrameError::Device(_) => Self::Failed,
        }
    }
}

impl Ethernet for VirtioEthernet {
    fn mac_address(&self) -> [u8; 6] {
        let low = self.mac_low.load(Relaxed).to_le_bytes();
        let high = self.mac_high.load(Relaxed).to_le_bytes();
        [low[0], low[1], low[2], low[3], high[0], high[1]]
    }

    fn link_up(&self) -> bool {
        if let Some(net) = self.net.try_lock() {
            let up = net.as_ref().is_some_and(VirtioNet::link_up);
            self.link.store(u8::from(up), Relaxed);
            return up;
        }
        self.link.load(Relaxed) != 0
    }

    fn send(&self, frame: &[u8]) -> Result<(), EthernetError> {
        let mut net = self.net.try_lock().ok_or(EthernetError::Busy)?;
        let net = net.as_mut().ok_or(EthernetError::Failed)?;
        Ok(net.send(frame)?)
    }

    fn receive(&self, buffer: &mut [u8]) -> Result<Option<usize>, EthernetError> {
        let mut net = self.net.try_lock().ok_or(EthernetError::Busy)?;
        let net = net.as_mut().ok_or(EthernetError::Failed)?;
        Ok(net.receive(buffer)?)
    }
}

macro_rules! define_virtio_net {
    ($node:ident) => {
        pub mod $node {
            use super::*;
            use hermes_kcore::device::Device;

            static BLOCK: DmaBlock<MEMORY> = DmaBlock::new();
            static STATE: VirtioEthernet = VirtioEthernet::new();
            static API: &'static dyn Ethernet = &STATE;

            fn init(_device: &'static Device) -> Result<(), i32> {
                STATE.start(&BLOCK).map_err(VirtioError::code)
            }

            hermes_kcore::device_define!(
                pub DEVICE,
                node = hermes_dt::nodes::$node,
                level = PreKernel1,
                init = init,
                api = &API,
            );
        }
    };
}

hermes_dt::dt_foreach_okay_virtio_device1!(define_virtio_net);
