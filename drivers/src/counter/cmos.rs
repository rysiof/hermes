//! The PC's CMOS clock as a counter of seconds, Zephyr's `counter_cmos`, `motorola,mc146818`: its calendar, decoded by
//! `hermes_kcore::calendar`'s `CmosFormat` from whichever format firmware left it in, read as the seconds since 1970.
//! It counts at 1 Hz, from wherever the calendar is, and can't be stopped or given an alarm or a top value, as
//! Zephyr's has none of those. It's the node's driver only where `RTC_MC146818` isn't, as Zephyr's two are.

use super::{Callback, Counter, CounterError};
use crate::shared::IrqCell;
use crate::shared::port::{read8, write8};
use hermes_kcore::calendar::{CmosFormat, CmosTime, count_of};

const SECONDS: u8 = 0x00;
const MINUTES: u8 = 0x02;
const HOURS: u8 = 0x04;
const WEEKDAY: u8 = 0x06;
const DAY: u8 = 0x07;
const MONTH: u8 = 0x08;
const YEAR: u8 = 0x09;
const STATUS_A: u8 = 0x0a;
const STATUS_B: u8 = 0x0b;
/// Where PC firmware and QEMU keep the century.
const CENTURY: u8 = 0x32;
const A_UPDATING: u8 = 1 << 7;
const B_BINARY: u8 = 1 << 2;
const B_24_HOURS: u8 = 1 << 1;
/// More than a second's update window can ask for.
const READ_ATTEMPTS: u32 = 100_000;

pub struct Cmos {
    index_port: u16,
    /// Index and data are two steps, which nothing else may come between; and the last count read.
    ports: IrqCell<u64>,
}

impl Cmos {
    pub const fn new(index_port: usize) -> Self {
        Self {
            index_port: index_port as u16,
            ports: IrqCell::new(0),
        }
    }

    fn read_register(&self, register: u8) -> u8 {
        write8(self.index_port, register);
        read8(self.index_port + 1)
    }

    fn registers(&self) -> CmosTime {
        CmosTime {
            second: self.read_register(SECONDS),
            minute: self.read_register(MINUTES),
            hour: self.read_register(HOURS),
            weekday: self.read_register(WEEKDAY),
            day: self.read_register(DAY),
            month: self.read_register(MONTH),
            year: self.read_register(YEAR),
            century: self.read_register(CENTURY),
        }
    }

    /// The seconds since 1970 by the calendar: not while it's updating, and the same twice in a row, as Zephyr's
    /// reads it until it is. A calendar that isn't one, or one always updating, is the last count again, as a count
    /// mustn't go back.
    fn seconds(&self) -> u64 {
        for _ in 0..READ_ATTEMPTS {
            let attempt = self.ports.with(|last| {
                if self.read_register(STATUS_A) & A_UPDATING != 0 {
                    return None;
                }
                let raw = self.registers();
                let b = self.read_register(STATUS_B);
                let format = CmosFormat {
                    binary: b & B_BINARY != 0,
                    hours_24: b & B_24_HOURS != 0,
                };
                (raw == self.registers()).then(|| {
                    *last = count_of(format.from_registers(&raw), *last);
                    *last
                })
            });
            if let Some(count) = attempt {
                return count;
            }
        }
        self.ports.with(|last| *last)
    }
}

impl Counter for Cmos {
    /// It's always counting.
    fn start(&self) -> Result<(), CounterError> {
        Ok(())
    }

    fn stop(&self) -> Result<(), CounterError> {
        Err(CounterError::NotSupported)
    }

    fn read(&self) -> u64 {
        self.seconds()
    }

    fn frequency(&self) -> u64 {
        1
    }

    fn top_value(&self) -> u64 {
        u64::from(u32::MAX)
    }

    fn set_top_value(&self, _top: u64, _on_wrap: Option<Callback>) -> Result<(), CounterError> {
        Err(CounterError::NotSupported)
    }

    fn set_alarm(&self, _ticks: u64, _callback: fn(usize), _arg: usize) -> Result<(), CounterError> {
        Err(CounterError::NotSupported)
    }

    fn cancel_alarm(&self) -> Result<(), CounterError> {
        Err(CounterError::NotSupported)
    }
}

macro_rules! define_cmos {
    ($node:ident) => {
        pub mod $node {
            use super::*;
            use hermes_dt::nodes::$node as node;

            static COUNTER: Cmos = Cmos::new(node::REG_ADDR);
            static API: &'static dyn Counter = &COUNTER;

            hermes_kcore::device_define!(pub DEVICE, node = node, level = PreKernel1, api = &API);
        }
    };
}

hermes_dt::dt_foreach_okay_motorola_mc146818!(define_cmos);
