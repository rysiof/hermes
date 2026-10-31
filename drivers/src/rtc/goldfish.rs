//! Google's Goldfish RTC, a 64-bit count of nanoseconds with an alarm. QEMU's RISC-V `virt` machine
//! has one. This class deals in whole seconds, so it's only ever given those.

use super::{AlarmSlot, Rtc, SecondsClock};
use crate::shared::Mmio;

const TIME_LOW: usize = 0x00;
const TIME_HIGH: usize = 0x04;
const ALARM_LOW: usize = 0x08;
const ALARM_HIGH: usize = 0x0c;
const IRQ_ENABLED: usize = 0x10;
const CLEAR_ALARM: usize = 0x14;
const CLEAR_INTERRUPT: usize = 0x1c;

const NANOS_PER_SECOND: u64 = 1_000_000_000;

pub struct Goldfish {
    registers: Mmio,
    alarm: AlarmSlot,
}

impl Goldfish {
    pub const fn new(address: usize) -> Self {
        Self {
            registers: Mmio(address),
            alarm: AlarmSlot::new(),
        }
    }

    pub fn on_interrupt(&self) {
        self.disarm();
        self.alarm.fire();
    }

    /// The high half is what has to go first for both registers: writing the low half is what
    /// makes it take effect.
    fn write_pair(&self, high: usize, low: usize, value: u64) {
        self.registers.write(high, (value >> 32) as u32);
        self.registers.write(low, value as u32);
    }
}

impl SecondsClock for Goldfish {
    /// As far as a signed count of nanoseconds goes.
    const MAX_SECONDS: u64 = i64::MAX as u64 / NANOS_PER_SECOND;

    fn alarm_slot(&self) -> &AlarmSlot {
        &self.alarm
    }

    /// Reading the low half latches the high half, so this order always gets one moment's time.
    fn seconds(&self) -> u64 {
        let low = u64::from(self.registers.read(TIME_LOW));
        let high = u64::from(self.registers.read(TIME_HIGH));
        (high << 32 | low) / NANOS_PER_SECOND
    }

    fn set_seconds(&self, seconds: u64) {
        self.write_pair(TIME_HIGH, TIME_LOW, seconds * NANOS_PER_SECOND);
    }

    fn arm(&self, seconds: u64) {
        self.registers.write(IRQ_ENABLED, 1);
        self.write_pair(ALARM_HIGH, ALARM_LOW, seconds * NANOS_PER_SECOND);
    }

    fn disarm(&self) {
        self.registers.write(IRQ_ENABLED, 0);
        self.registers.write(CLEAR_ALARM, 1);
        self.registers.write(CLEAR_INTERRUPT, 1);
    }
}

macro_rules! define_goldfish {
    ($node:ident) => {
        pub mod $node {
            use super::*;
            use hermes_dt::nodes::$node as node;

            static RTC: Goldfish = Goldfish::new(node::REG_ADDR);
            static API: &'static dyn Rtc = &RTC;

            pub fn on_interrupt() {
                RTC.on_interrupt();
            }

            hermes_kcore::device_define!(pub DEVICE, node = node, level = PreKernel1, api = &API);
        }
    };
}

hermes_dt::dt_foreach_okay_google_goldfish_rtc!(define_goldfish);
