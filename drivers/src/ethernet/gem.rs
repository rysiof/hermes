//! Cadence's GEM, after Zephyr's `eth_xlnx_gem`: on the FU540 (QEMU's `sifive_u`), the Zynq-7000
//! (`xilinx-zynq-a9`) and the ZynqMP (`xlnx-zcu102`). What it does is `hermes_kcore::ethernet::gem`'s; this
//! opens its registers and memory, asks its PHY about the link over its own MDIO, and passes on its interrupt.

use super::dma::{DmaBlock, Memory};
use super::{Ethernet, EthernetError};
use crate::bus::{BusLock, Mmio, SetOnce};
use core::sync::atomic::{AtomicU8, AtomicU32, Ordering::Relaxed};
use hermes_kcore::ethernet::gem::{self as logic, Gem, MEMORY};
use hermes_kcore::irq::IrqClaim;
use hermes_kcore::mdio::{GemMdio, REGISTER_STATUS};

/// The status register's link bit.
const LINK: u16 = 1 << 2;
/// A PHY address of this means look for the first that answers.
const ANY_PHY: u8 = 32;

pub struct Controller {
    base: usize,
    configured_mac: [u8; 6],
    phy: u8,
    gem: BusLock<Option<Gem<Mmio, Memory>>>,
    running: AtomicU8,
    mac_low: AtomicU32,
    mac_high: AtomicU32,
    link: AtomicU8,
    interrupts: AtomicU32,
    wake: SetOnce<fn()>,
}

impl Controller {
    pub const fn new(base: usize, configured_mac: [u8; 6], phy: u8) -> Self {
        Self {
            base,
            configured_mac,
            phy,
            gem: BusLock::new(None),
            running: AtomicU8::new(0),
            mac_low: AtomicU32::new(0),
            mac_high: AtomicU32::new(0),
            link: AtomicU8::new(0),
            interrupts: AtomicU32::new(0),
            wake: SetOnce::new(),
        }
    }

    pub fn init(&self, block: &'static DmaBlock<MEMORY>) -> Result<(), i32> {
        const EIO: i32 = -5;
        let memory = block.take().ok_or(EIO)?;
        let gem = Gem::start(Mmio(self.base), memory, self.configured_mac).map_err(|error| error.code())?;
        let mac = gem.mac();
        self.mac_low
            .store(u32::from_le_bytes([mac[0], mac[1], mac[2], mac[3]]), Relaxed);
        self.mac_high.store(u32::from_le_bytes([mac[4], mac[5], 0, 0]), Relaxed);
        *self.gem.try_lock().ok_or(EIO)? = Some(gem);
        self.running.store(1, Relaxed);
        Ok(())
    }

    pub fn on_interrupt(&self) -> IrqClaim {
        if self.running.load(Relaxed) == 0 {
            return IrqClaim::NotMine;
        }
        // Reading it is what clears it, so it's read by itself, without waiting for the controller.
        if logic::take_interrupt(&mut Mmio(self.base)) == 0 {
            return IrqClaim::NotMine;
        }
        self.interrupts.fetch_add(1, Relaxed);
        if let Some(wake) = self.wake.get() {
            wake();
        }
        IrqClaim::Handled
    }

    /// Its PHY's status, by the controller's own MDIO, which needs the controller to itself while it asks.
    fn phy_status(&self) -> Option<u16> {
        let _held = self.gem.try_lock()?;
        let mut mdio = GemMdio::new(Mmio(self.base));
        if self.phy != ANY_PHY {
            return mdio.read(self.phy, REGISTER_STATUS).ok();
        }
        (0..ANY_PHY)
            .filter_map(|phy| mdio.read(phy, REGISTER_STATUS).ok())
            .find(|status| *status != hermes_kcore::mdio::ABSENT)
    }
}

impl Ethernet for Controller {
    fn mac_address(&self) -> [u8; 6] {
        let low = self.mac_low.load(Relaxed).to_le_bytes();
        let high = self.mac_high.load(Relaxed).to_le_bytes();
        [low[0], low[1], low[2], low[3], high[0], high[1]]
    }

    fn link_up(&self) -> bool {
        match self.phy_status() {
            Some(status) => {
                let up = status != hermes_kcore::mdio::ABSENT && status & LINK != 0;
                self.link.store(u8::from(up), Relaxed);
                up
            }
            None => self.link.load(Relaxed) != 0,
        }
    }

    fn send(&self, frame: &[u8]) -> Result<(), EthernetError> {
        let mut gem = self.gem.try_lock().ok_or(EthernetError::Busy)?;
        let gem = gem.as_mut().ok_or(EthernetError::Failed)?;
        Ok(gem.send(frame)?)
    }

    fn receive(&self, buffer: &mut [u8]) -> Result<Option<usize>, EthernetError> {
        let mut gem = self.gem.try_lock().ok_or(EthernetError::Busy)?;
        let gem = gem.as_mut().ok_or(EthernetError::Failed)?;
        Ok(gem.receive(buffer)?)
    }

    fn set_multicast_filter(&self, groups: Option<&[[u8; 6]]>) -> Result<(), EthernetError> {
        let mut gem = self.gem.try_lock().ok_or(EthernetError::Busy)?;
        gem.as_mut().ok_or(EthernetError::Failed)?.set_multicast(groups);
        Ok(())
    }

    fn set_wake(&self, wake: &'static fn()) {
        self.wake.set(wake);
    }

    fn interrupts(&self) -> u32 {
        self.interrupts.load(Relaxed)
    }
}

macro_rules! define_gem {
    ($node:ident) => {
        pub mod $node {
            use super::*;
            use hermes_dt::nodes::$node as node;
            use hermes_kcore::device::Device;

            static BLOCK: DmaBlock<MEMORY> = DmaBlock::new();
            pub static CONTROLLER: Controller = Controller::new(
                node::REG_ADDR,
                {
                    let m = node::LOCAL_MAC_ADDRESS;
                    [m[0] as u8, m[1] as u8, m[2] as u8, m[3] as u8, m[4] as u8, m[5] as u8]
                },
                node::PHY_ADDRESS as u8,
            );
            static API: &'static dyn Ethernet = &CONTROLLER;

            fn init(_device: &'static Device) -> Result<(), i32> {
                CONTROLLER.init(&BLOCK)
            }

            pub fn on_interrupt(_arg: usize) -> IrqClaim {
                CONTROLLER.on_interrupt()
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

hermes_dt::dt_foreach_okay_cdns_gem!(define_gem);
