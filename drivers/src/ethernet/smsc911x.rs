//! SMSC's LAN9118 family, after Zephyr's `eth_smsc911x`: the LAN9220 on Arm's MPS2 AN385, which QEMU models as a
//! LAN9118. What it does is `hermes_kcore::ethernet::lan9118`'s; there's no DMA, so this is only its registers,
//! a lock, and its interrupt.

use super::{Ethernet, EthernetError};
use crate::bus::{BusLock, Mmio, SetOnce};
use core::sync::atomic::{AtomicU8, AtomicU32, Ordering::Relaxed};
use hermes_kcore::ethernet::lan9118::{self as logic, Lan9118};
use hermes_kcore::irq::IrqClaim;

pub struct Chip {
    base: usize,
    configured_mac: [u8; 6],
    chip: BusLock<Option<Lan9118<Mmio>>>,
    running: AtomicU8,
    mac_low: AtomicU32,
    mac_high: AtomicU32,
    link: AtomicU8,
    interrupts: AtomicU32,
    wake: SetOnce<fn()>,
}

impl Chip {
    pub const fn new(base: usize, configured_mac: [u8; 6]) -> Self {
        Self {
            base,
            configured_mac,
            chip: BusLock::new(None),
            running: AtomicU8::new(0),
            mac_low: AtomicU32::new(0),
            mac_high: AtomicU32::new(0),
            link: AtomicU8::new(0),
            interrupts: AtomicU32::new(0),
            wake: SetOnce::new(),
        }
    }

    pub fn init(&self) -> Result<(), i32> {
        const EIO: i32 = -5;
        let chip = Lan9118::start(Mmio(self.base), self.configured_mac).map_err(|error| error.code())?;
        let mac = chip.mac();
        self.mac_low
            .store(u32::from_le_bytes([mac[0], mac[1], mac[2], mac[3]]), Relaxed);
        self.mac_high.store(u32::from_le_bytes([mac[4], mac[5], 0, 0]), Relaxed);
        *self.chip.try_lock().ok_or(EIO)? = Some(chip);
        self.running.store(1, Relaxed);
        Ok(())
    }

    /// Clears what it interrupted for, which only touches INT_STS and INT_EN, so it needn't wait for the lock.
    pub fn on_interrupt(&self) -> IrqClaim {
        if self.running.load(Relaxed) == 0 || logic::take_interrupt(&mut Mmio(self.base)) == 0 {
            return IrqClaim::NotMine;
        }
        self.interrupts.fetch_add(1, Relaxed);
        if let Some(wake) = self.wake.get() {
            wake();
        }
        IrqClaim::Handled
    }
}

impl Ethernet for Chip {
    fn mac_address(&self) -> [u8; 6] {
        let low = self.mac_low.load(Relaxed).to_le_bytes();
        let high = self.mac_high.load(Relaxed).to_le_bytes();
        [low[0], low[1], low[2], low[3], high[0], high[1]]
    }

    fn link_up(&self) -> bool {
        if let Some(mut chip) = self.chip.try_lock() {
            let up = chip.as_mut().is_some_and(Lan9118::link_up);
            self.link.store(u8::from(up), Relaxed);
            return up;
        }
        self.link.load(Relaxed) != 0
    }

    fn send(&self, frame: &[u8]) -> Result<(), EthernetError> {
        let mut chip = self.chip.try_lock().ok_or(EthernetError::Busy)?;
        let chip = chip.as_mut().ok_or(EthernetError::Failed)?;
        Ok(chip.send(frame)?)
    }

    fn receive(&self, buffer: &mut [u8]) -> Result<Option<usize>, EthernetError> {
        let mut chip = self.chip.try_lock().ok_or(EthernetError::Busy)?;
        let chip = chip.as_mut().ok_or(EthernetError::Failed)?;
        Ok(chip.receive(buffer)?)
    }

    fn set_multicast_filter(&self, groups: Option<&[[u8; 6]]>) -> Result<(), EthernetError> {
        let mut chip = self.chip.try_lock().ok_or(EthernetError::Busy)?;
        let chip = chip.as_mut().ok_or(EthernetError::Failed)?;
        chip.set_multicast(groups).ok_or(EthernetError::Failed)
    }

    fn set_wake(&self, wake: &'static fn()) {
        self.wake.set(wake);
    }

    fn interrupts(&self) -> u32 {
        self.interrupts.load(Relaxed)
    }
}

macro_rules! define_smsc911x {
    ($node:ident) => {
        pub mod $node {
            use super::*;
            use hermes_dt::nodes::$node as node;
            use hermes_kcore::device::Device;

            pub static CHIP: Chip = Chip::new(node::REG_ADDR, {
                let m = node::LOCAL_MAC_ADDRESS;
                [m[0] as u8, m[1] as u8, m[2] as u8, m[3] as u8, m[4] as u8, m[5] as u8]
            });
            static API: &'static dyn Ethernet = &CHIP;

            fn init(_device: &'static Device) -> Result<(), i32> {
                CHIP.init()
            }

            pub fn on_interrupt(_arg: usize) -> IrqClaim {
                CHIP.on_interrupt()
            }

            hermes_kcore::device_define!(
                pub DEVICE,
                node = hermes_dt::nodes::$node,
                // Before interrupts are on: until it's told otherwise, its line is active low, which an NVIC takes
                // as asserted, and a line that nothing claims gets masked.
                level = PreKernel1,
                init = init,
                api = &API,
            );
        }
    };
}

hermes_dt::dt_foreach_okay_smsc_lan9220!(define_smsc911x);
