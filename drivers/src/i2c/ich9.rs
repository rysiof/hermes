//! Intel's ICH9 SMBus controller, found on PCI. How it's driven is `hermes_kcore::i2c::smbus`, which
//! also says what it can't do. It's polled: its interrupt is left alone.

use crate::bus::BusLock;
use crate::storage::pci;
use core::arch::asm;
use hermes_kcore::i2c::smbus::Smbus;
use hermes_kcore::i2c::{I2cBus, I2cError, I2cMsg};
use hermes_kcore::regs::Regs;

const SMB_BASE_BAR: usize = 4;
const HOSTC: usize = 0x40;
const HOSTC_HST_EN: u32 = 1 << 0;
const HOSTC_I2C_EN: u32 = 1 << 2;

/// Its registers, which are bytes in I/O space.
pub struct Ports(u16);

impl Regs for Ports {
    fn read(&mut self, offset: usize) -> u32 {
        let value: u8;
        // SAFETY: the devicetree gives this device this I/O range, and `start` put it there.
        unsafe {
            asm!("in al, dx", in("dx") self.0 + offset as u16, out("al") value, options(nomem, nostack));
        }
        u32::from(value)
    }

    fn write(&mut self, offset: usize, value: u32) {
        // SAFETY: as in `read`.
        unsafe {
            asm!("out dx, al", in("dx") self.0 + offset as u16, in("al") value as u8, options(nomem, nostack));
        }
    }
}

pub struct Bus {
    inner: BusLock<Smbus<Ports>>,
}

impl Bus {
    pub const fn new(port: u16) -> Self {
        Self {
            inner: BusLock::new(Smbus::new(Ports(port))),
        }
    }
}

impl I2cBus for Bus {
    fn transfer(&self, address: u8, messages: &mut [I2cMsg]) -> Result<(), I2cError> {
        self.inner.lock().ok_or(I2cError::Busy)?.transfer(address, messages)
    }
}

macro_rules! define_ich9 {
    ($node:ident) => {
        pub mod $node {
            use super::*;
            use crate::i2c::I2cRef;
            use hermes_dt::nodes::$node as node;
            use hermes_kcore::device::Device;

            pub static BUS: Bus = Bus::new(node::IO_BASE as u16);
            static API: I2cRef = &BUS;

            fn init(_device: &'static Device) -> Result<(), i32> {
                let found = pci::at(node::SLOT as usize, node::FUNCTION as usize, node::VENDOR_ID as u16, node::DEVICE_ID as u16);
                let function = found.ok_or(-19)?;
                function.map_io_bar(SMB_BASE_BAR, node::IO_BASE as u16);
                // With I2C mode on, a block write has no count byte in it, so it's a plain write.
                let hostc = function.config_read32(HOSTC);
                function.config_write32(HOSTC, hostc | HOSTC_HST_EN | HOSTC_I2C_EN);
                Ok(())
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

hermes_dt::dt_foreach_okay_intel_pch_smbus!(define_ich9);
