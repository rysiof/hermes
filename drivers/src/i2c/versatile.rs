//! ARM's SBCon two-wire interface, as on the MPS2 boards, which is two lines to move by hand, and
//! Zephyr's `i2c_sbcon`. The moving by hand is `hermes_kcore::i2c::bitbang`.
//!
//! Reading a line back gives the data line's real level, but only ever this end's own clock: a target
//! stretching the clock isn't noticed, as on Zephyr's. Nothing that QEMU has does that.

use crate::bus::{BusLock, Mmio};
use hermes_kcore::i2c::bitbang::{BitBang, I2cLines};
use hermes_kcore::i2c::{I2cBus, I2cError, I2cMsg};
use hermes_kcore::regs::Regs;

const CONTROL_GET_SET: usize = 0;
const CONTROL_CLEAR: usize = 4;
const SCL: u32 = 1 << 0;
const SDA: u32 = 1 << 1;

/// The FPGA's own clock, which the core runs at too. A loop of this takes about three cycles.
const CPU_HZ: u32 = 25_000_000;
const CYCLES_PER_SPIN: u32 = 3;

pub struct Lines {
    regs: Mmio,
    spins: u32,
}

impl Lines {
    fn write(&mut self, line: u32, high: bool) {
        self.regs
            .write(if high { CONTROL_GET_SET } else { CONTROL_CLEAR }, line);
    }
}

impl I2cLines for Lines {
    fn set_scl(&mut self, high: bool) {
        self.write(SCL, high);
    }

    fn set_sda(&mut self, high: bool) {
        self.write(SDA, high);
    }

    fn read_scl(&mut self) -> bool {
        self.regs.read(CONTROL_GET_SET) & SCL != 0
    }

    fn read_sda(&mut self) -> bool {
        self.regs.read(CONTROL_GET_SET) & SDA != 0
    }

    fn delay(&mut self) {
        for _ in 0..self.spins {
            core::hint::spin_loop();
        }
    }
}

pub struct Bus {
    inner: BusLock<BitBang<Lines>>,
}

impl Bus {
    pub const fn new(base: usize, frequency: u32) -> Self {
        Self {
            inner: BusLock::new(BitBang::new(Lines {
                regs: Mmio(base),
                spins: CPU_HZ / (4 * frequency) / CYCLES_PER_SPIN,
            })),
        }
    }

    pub fn init(&self) -> Result<(), I2cError> {
        self.inner.lock().ok_or(I2cError::Busy)?.recover()
    }
}

impl I2cBus for Bus {
    fn transfer(&self, address: u8, messages: &mut [I2cMsg]) -> Result<(), I2cError> {
        self.inner.lock().ok_or(I2cError::Busy)?.transfer(address, messages)
    }
}

macro_rules! define_versatile {
    ($node:ident) => {
        pub mod $node {
            use super::*;
            use crate::i2c::I2cRef;
            use hermes_kcore::device::Device;

            pub static BUS: Bus = Bus::new(hermes_dt::nodes::$node::REG_ADDR, hermes_dt::nodes::$node::CLOCK_FREQUENCY);
            static API: I2cRef = &BUS;

            // A bus left stuck by whatever ran before this gets freed here, and if it can't be, this
            // doesn't stop anything else starting.
            fn init(_device: &'static Device) -> Result<(), i32> {
                BUS.init().map_err(|_| -5)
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

hermes_dt::dt_foreach_okay_arm_versatile_i2c!(define_versatile);
