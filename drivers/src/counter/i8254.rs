//! The PC's 8254 programmable interval timer, channel 0: 16 bits counting down at 1.19 MHz. It's
//! too short to be a counter by itself, so it's a counter by counting in interrupts, each at most
//! some 40 ms apart. Zephyr has no driver for it. It's reached through ports.

use super::segmented::{DownTimer, SegmentCounter};
use crate::shared::port::{read8, write8};

const COMMAND_OFFSET: u16 = 3;

/// Channel 0, both bytes, mode 0: one interrupt when it gets to zero, while it goes on counting.
const COMMAND_RUN: u8 = 0x30;
const COMMAND_LATCH: u8 = 0x00;
/// Read back the status, not the count, of channel 0.
const COMMAND_READ_STATUS: u8 = 0xe2;
/// Whether it has got to zero. After that, the count alone can't be told from an earlier one.
const STATUS_OUTPUT: u8 = 1 << 7;
/// Leaves room to tell a count that has gone round from one that hasn't.
const MAX_LOAD: u64 = 0xc000;
const WRAP: u64 = 1 << 16;

pub struct I8254 {
    port: u16,
    clock_hz: u64,
}

impl I8254 {
    pub const fn new(port: usize, clock_hz: u32) -> Self {
        Self {
            port: port as u16,
            clock_hz: clock_hz as u64,
        }
    }

    fn count(&self) -> u64 {
        write8(self.port + COMMAND_OFFSET, COMMAND_LATCH);
        let low = read8(self.port);
        let high = read8(self.port);
        u64::from(u16::from_le_bytes([low, high]))
    }

    fn output(&self) -> bool {
        write8(self.port + COMMAND_OFFSET, COMMAND_READ_STATUS);
        read8(self.port) & STATUS_OUTPUT != 0
    }

    /// Firmware leaves it interrupting away, for a line that's about to be enabled.
    fn init(&self) {
        write8(self.port + COMMAND_OFFSET, COMMAND_RUN);
    }
}

impl DownTimer for I8254 {
    const MIN_LOAD: u64 = 16;
    const MAX_LOAD: u64 = MAX_LOAD;

    fn frequency(&self) -> u64 {
        self.clock_hz
    }

    fn run(&self, ticks: u64) {
        let [low, high] = (ticks as u16).to_le_bytes();
        write8(self.port + COMMAND_OFFSET, COMMAND_RUN);
        write8(self.port, low);
        write8(self.port, high);
    }

    /// There's nothing to do about it being stopped but to mask its effects: it can't really stop.
    /// With no new count, a counter in mode 0 has its output low and waits.
    fn halt(&self) {
        write8(self.port + COMMAND_OFFSET, COMMAND_RUN);
    }

    fn elapsed(&self, load: u64) -> u64 {
        // The count is only known to belong to this period if it's still going afterwards. If not,
        // that count might be from either side of the end, so it takes another.
        let count = self.count();
        if !self.output() {
            return load.saturating_sub(count);
        }
        load + (WRAP - self.count()) % WRAP
    }

    fn period_ended(&self, _load: u64) -> bool {
        self.output()
    }
}

macro_rules! define_i8254 {
    ($node:ident) => {
        pub mod $node {
            use super::*;
            use crate::counter::Counter;
            use hermes_dt::nodes::$node as node;
            use hermes_kcore::device::Device;

            static COUNTER: SegmentCounter<I8254> =
                SegmentCounter::new(I8254::new(node::REG_ADDR, node::CLOCK_FREQUENCY), u32::MAX as u64);
            static API: &'static dyn Counter = &COUNTER;

            fn init(_device: &'static Device) -> Result<(), i32> {
                I8254::new(node::REG_ADDR, node::CLOCK_FREQUENCY).init();
                Ok(())
            }

            pub fn on_interrupt() {
                COUNTER.on_interrupt();
            }

            hermes_kcore::device_define!(pub DEVICE, node = node, level = PreKernel1, init = init, api = &API);
        }
    };
}

hermes_dt::dt_foreach_okay_intel_i8254!(define_i8254);
