//! ARM PL031: a 32-bit count of seconds with a match register. QEMU's `virt` machine has one.

use super::{AlarmSlot, Rtc, SecondsClock};
use crate::shared::Mmio;

const DATA: usize = 0x00;
const MATCH: usize = 0x04;
const LOAD: usize = 0x08;
const CONTROL: usize = 0x0c;
const INTERRUPT_MASK: usize = 0x10;
const MASKED_STATUS: usize = 0x18;
const INTERRUPT_CLEAR: usize = 0x1c;

const CONTROL_START: u32 = 1;
const INTERRUPT_MATCH: u32 = 1;

pub struct Pl031 {
    registers: Mmio,
    alarm: AlarmSlot,
}

impl Pl031 {
    pub const fn new(address: usize) -> Self {
        Self {
            registers: Mmio(address),
            alarm: AlarmSlot::new(),
        }
    }

    /// Starts it counting, if nothing already has, which would otherwise read as a stopped clock.
    fn start(&self) {
        self.registers.write(CONTROL, CONTROL_START);
    }

    pub fn on_interrupt(&self) {
        if self.registers.read(MASKED_STATUS) & INTERRUPT_MATCH == 0 {
            return;
        }
        self.disarm();
        self.alarm.fire();
    }
}

impl SecondsClock for Pl031 {
    const MAX_SECONDS: u64 = u32::MAX as u64;

    fn alarm_slot(&self) -> &AlarmSlot {
        &self.alarm
    }

    fn seconds(&self) -> u64 {
        u64::from(self.registers.read(DATA))
    }

    fn set_seconds(&self, seconds: u64) {
        self.registers.write(LOAD, seconds as u32);
    }

    fn arm(&self, seconds: u64) {
        self.registers.write(MATCH, seconds as u32);
        self.registers.write(INTERRUPT_MASK, INTERRUPT_MATCH);
    }

    fn disarm(&self) {
        self.registers.write(INTERRUPT_MASK, 0);
        self.registers.write(INTERRUPT_CLEAR, INTERRUPT_MATCH);
    }
}

macro_rules! define_pl031 {
    ($node:ident) => {
        pub mod $node {
            use super::*;
            use hermes_dt::nodes::$node as node;
            use hermes_kcore::device::Device;

            static RTC: Pl031 = Pl031::new(node::REG_ADDR);
            static API: &'static dyn Rtc = &RTC;

            fn init(_device: &'static Device) -> Result<(), i32> {
                RTC.start();
                Ok(())
            }

            pub fn on_interrupt() {
                RTC.on_interrupt();
            }

            hermes_kcore::device_define!(pub DEVICE, node = node, level = PreKernel1, init = init, api = &API);
        }
    };
}

hermes_dt::dt_foreach_okay_arm_pl031!(define_pl031);
