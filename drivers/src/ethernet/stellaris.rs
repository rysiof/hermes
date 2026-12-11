//! TI's Stellaris Ethernet controller, as on the LM3S6965: Zephyr's `eth_stellaris`, which QEMU's `lm3s6965evb`
//! models as `stellaris_enet`. What it does is `hermes_kcore::ethernet::stellaris`'s; there's no DMA, so this is
//! only its registers, its clocks, a lock, and its interrupt.
//!
//! Its PHY is behind MII registers that QEMU doesn't model, so the link isn't asked about: it says it's up, as an
//! interface that can't tell does.

use super::{Ethernet, EthernetError};
use crate::bus::{BusLock, Mmio, SetOnce};
use crate::soc::stellaris as soc;
use core::sync::atomic::{AtomicU8, AtomicU32, Ordering::Relaxed};
use hermes_kcore::ethernet::stellaris::{self as logic, Stellaris};
use hermes_kcore::irq::IrqClaim;

pub struct Controller {
    base: usize,
    configured_mac: [u8; 6],
    mac_low: AtomicU32,
    mac_high: AtomicU32,
    controller: BusLock<Option<Stellaris<Mmio>>>,
    running: AtomicU8,
    interrupts: AtomicU32,
    /// Frames lost to a full receive FIFO, as FOV says.
    overruns: AtomicU32,
    /// A receive error, RXER, said by the interrupt and dealt with under the lock, by emptying the receive FIFO.
    rx_error: AtomicU8,
    wake: SetOnce<fn()>,
}

impl Controller {
    pub const fn new(base: usize, configured_mac: [u8; 6]) -> Self {
        Self {
            base,
            configured_mac,
            mac_low: AtomicU32::new(0),
            mac_high: AtomicU32::new(0),
            controller: BusLock::new(None),
            running: AtomicU8::new(0),
            interrupts: AtomicU32::new(0),
            overruns: AtomicU32::new(0),
            rx_error: AtomicU8::new(0),
            wake: SetOnce::new(),
        }
    }

    pub fn init(&self) -> Result<(), i32> {
        const EIO: i32 = -5;
        soc::ethernet_clock_enable();
        let controller = Stellaris::start(Mmio(self.base), self.configured_mac).map_err(|error| error.code())?;
        let mac = controller.mac();
        self.mac_low
            .store(u32::from_le_bytes([mac[0], mac[1], mac[2], mac[3]]), Relaxed);
        self.mac_high.store(u32::from_le_bytes([mac[4], mac[5], 0, 0]), Relaxed);
        *self.controller.try_lock().ok_or(EIO)? = Some(controller);
        self.running.store(1, Relaxed);
        Ok(())
    }

    /// Acknowledges what it interrupted for, masking a frame's interrupt until the frames are taken, which only
    /// touches RIS and IM, so it needn't wait for the lock. A receive error is left to `receive`, which has it.
    pub fn on_interrupt(&self) -> IrqClaim {
        if self.running.load(Relaxed) == 0 {
            return IrqClaim::NotMine;
        }
        let causes = logic::take_interrupt(&mut Mmio(self.base));
        if causes == 0 {
            return IrqClaim::NotMine;
        }
        if causes & logic::INT_FOV != 0 {
            self.overruns.fetch_add(1, Relaxed);
        }
        if causes & logic::INT_RXER != 0 {
            self.rx_error.store(1, Relaxed);
        }
        self.interrupts.fetch_add(1, Relaxed);
        if let Some(wake) = self.wake.get() {
            wake();
        }
        IrqClaim::Handled
    }
}

impl Ethernet for Controller {
    fn mac_address(&self) -> [u8; 6] {
        let low = self.mac_low.load(Relaxed).to_le_bytes();
        let high = self.mac_high.load(Relaxed).to_le_bytes();
        [low[0], low[1], low[2], low[3], high[0], high[1]]
    }

    fn link_up(&self) -> bool {
        true
    }

    fn send(&self, frame: &[u8]) -> Result<(), EthernetError> {
        let mut controller = self.controller.try_lock().ok_or(EthernetError::Busy)?;
        let controller = controller.as_mut().ok_or(EthernetError::Failed)?;
        Ok(controller.send(frame)?)
    }

    fn receive(&self, buffer: &mut [u8]) -> Result<Option<usize>, EthernetError> {
        let mut controller = self.controller.try_lock().ok_or(EthernetError::Busy)?;
        let controller = controller.as_mut().ok_or(EthernetError::Failed)?;
        if self.rx_error.swap(0, Relaxed) != 0 {
            controller.reset_rx();
        }
        Ok(controller.receive(buffer)?)
    }

    fn set_wake(&self, wake: &'static fn()) {
        self.wake.set(wake);
    }

    fn interrupts(&self) -> u32 {
        self.interrupts.load(Relaxed)
    }
}

impl Controller {
    /// Frames lost to a full receive FIFO.
    pub fn overruns(&self) -> u32 {
        self.overruns.load(Relaxed)
    }
}

macro_rules! define_stellaris {
    ($node:ident) => {
        pub mod $node {
            use super::*;
            use hermes_dt::nodes::$node as node;
            use hermes_kcore::device::Device;

            pub static CONTROLLER: Controller = Controller::new(node::REG_ADDR, {
                let m = node::LOCAL_MAC_ADDRESS;
                [m[0] as u8, m[1] as u8, m[2] as u8, m[3] as u8, m[4] as u8, m[5] as u8]
            });
            static API: &'static dyn Ethernet = &CONTROLLER;

            fn init(_device: &'static Device) -> Result<(), i32> {
                CONTROLLER.init()
            }

            pub fn on_interrupt(_arg: usize) -> IrqClaim {
                CONTROLLER.on_interrupt()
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

hermes_dt::dt_foreach_okay_ti_stellaris_ethernet!(define_stellaris);
