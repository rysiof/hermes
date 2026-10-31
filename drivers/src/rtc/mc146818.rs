//! The Motorola MC146818, the PC's CMOS clock, through its index and data ports. It holds a calendar
//! rather than a count, in whichever format firmware left it, and takes hours in its alarm, not dates.

use super::{DateTime, Rtc, RtcError};
use crate::shared::port::{read8, write8};
use crate::shared::{Callback, IrqCell};
use hermes_kcore::calendar::{CMOS_ALARM_MAX_SECONDS, CmosFormat, CmosTime, seconds_until};

const SECONDS: u8 = 0x00;
const ALARM_SECONDS: u8 = 0x01;
const MINUTES: u8 = 0x02;
const ALARM_MINUTES: u8 = 0x03;
const HOURS: u8 = 0x04;
const ALARM_HOURS: u8 = 0x05;
const WEEKDAY: u8 = 0x06;
const DAY: u8 = 0x07;
const MONTH: u8 = 0x08;
const YEAR: u8 = 0x09;
const STATUS_A: u8 = 0x0a;
const STATUS_B: u8 = 0x0b;
const STATUS_C: u8 = 0x0c;
/// Where PC firmware and QEMU keep the century. The chip itself has nowhere.
const CENTURY: u8 = 0x32;

const A_UPDATING: u8 = 1 << 7;
const A_DIVIDER_MASK: u8 = 0b0111 << 4;
/// The divider for the usual 32.768 kHz crystal, with the periodic rate at its default. Anything
/// else in the divider stops the clock.
const A_RUNNING: u8 = 0x26;
const B_HALT_UPDATES: u8 = 1 << 7;
const B_ALARM_INTERRUPT: u8 = 1 << 5;
const B_BINARY: u8 = 1 << 2;
const B_24_HOURS: u8 = 1 << 1;
const C_ALARM: u8 = 1 << 5;

/// More tries than a second's worth of the chip's 244 us update window can ask for, and few enough
/// not to hang on a clock that's always updating.
const READ_ATTEMPTS: u32 = 100_000;

pub struct Mc146818 {
    index_port: u16,
    alarm: IrqCell<Option<Callback>>,
}

impl Mc146818 {
    pub const fn new(index_port: usize) -> Self {
        Self {
            index_port: index_port as u16,
            alarm: IrqCell::new(None),
        }
    }

    /// Index and data are two steps, so these need interrupts masked, as all their callers have.
    fn read(&self, register: u8) -> u8 {
        write8(self.index_port, register);
        read8(self.index_port + 1)
    }

    fn write(&self, register: u8, value: u8) {
        write8(self.index_port, register);
        write8(self.index_port + 1, value);
    }

    fn format(&self) -> CmosFormat {
        let b = self.read(STATUS_B);
        CmosFormat {
            binary: b & B_BINARY != 0,
            hours_24: b & B_24_HOURS != 0,
        }
    }

    fn registers(&self) -> CmosTime {
        CmosTime {
            second: self.read(SECONDS),
            minute: self.read(MINUTES),
            hour: self.read(HOURS),
            weekday: self.read(WEEKDAY),
            day: self.read(DAY),
            month: self.read(MONTH),
            year: self.read(YEAR),
            century: self.read(CENTURY),
        }
    }

    /// With interrupts masked, briefly at a time, as this can wait through an update.
    fn time_now(&self) -> Result<DateTime, RtcError> {
        for _ in 0..READ_ATTEMPTS {
            let attempt = self.alarm.with(|_| {
                if self.read(STATUS_A) & A_UPDATING != 0 {
                    return None;
                }
                let raw = self.registers();
                // Only a second's tick can change them, and then not while this was reading if
                // they read the same again.
                (raw == self.registers()).then(|| self.format().from_registers(&raw))
            });
            if let Some(parsed) = attempt {
                return parsed.ok_or(RtcError::TimeUnset);
            }
        }
        Err(RtcError::TimeUnset)
    }

    fn start(&self) {
        self.alarm.with(|_| {
            if self.read(STATUS_A) & A_DIVIDER_MASK != A_RUNNING & A_DIVIDER_MASK {
                self.write(STATUS_A, A_RUNNING);
            }
            self.write(STATUS_B, self.read(STATUS_B) & !(B_ALARM_INTERRUPT | B_HALT_UPDATES));
            // Reading this is what clears it, and the line stays up until it's done.
            let _ = self.read(STATUS_C);
        });
    }

    pub fn on_interrupt(&self) {
        let callback = self.alarm.with(|alarm| {
            if self.read(STATUS_C) & C_ALARM == 0 {
                return None;
            }
            self.write(STATUS_B, self.read(STATUS_B) & !B_ALARM_INTERRUPT);
            alarm.take()
        });
        if let Some(callback) = callback {
            callback.call();
        }
    }
}

impl Rtc for Mc146818 {
    fn get_time(&self) -> Result<DateTime, RtcError> {
        self.time_now()
    }

    fn set_time(&self, time: &DateTime) -> Result<(), RtcError> {
        if !time.is_valid() {
            return Err(RtcError::InvalidTime);
        }
        self.alarm.with(|_| {
            let raw = self.format().to_registers(time);
            let b = self.read(STATUS_B);
            self.write(STATUS_B, b | B_HALT_UPDATES);
            self.write(SECONDS, raw.second);
            self.write(MINUTES, raw.minute);
            self.write(HOURS, raw.hour);
            self.write(WEEKDAY, raw.weekday);
            self.write(DAY, raw.day);
            self.write(MONTH, raw.month);
            self.write(YEAR, raw.year);
            self.write(CENTURY, raw.century);
            self.write(STATUS_B, b & !B_HALT_UPDATES);
        });
        Ok(())
    }

    fn set_alarm(&self, at: &DateTime, callback: fn(usize), arg: usize) -> Result<(), RtcError> {
        if seconds_until(&self.time_now()?, at)? > CMOS_ALARM_MAX_SECONDS {
            return Err(RtcError::OutOfRange);
        }
        self.alarm.with(|alarm| {
            let format = self.format();
            let raw = format.to_registers(at);
            // Off first, so that the old alarm can't take the new one's callback.
            self.write(STATUS_B, self.read(STATUS_B) & !B_ALARM_INTERRUPT);
            let _ = self.read(STATUS_C);
            self.write(ALARM_SECONDS, raw.second);
            self.write(ALARM_MINUTES, raw.minute);
            self.write(ALARM_HOURS, format.hour_register(at.hour));
            *alarm = Some(Callback::new(callback, arg));
            self.write(STATUS_B, self.read(STATUS_B) | B_ALARM_INTERRUPT);
        });
        Ok(())
    }

    fn cancel_alarm(&self) -> Result<(), RtcError> {
        self.alarm.with(|alarm| {
            self.write(STATUS_B, self.read(STATUS_B) & !B_ALARM_INTERRUPT);
            let _ = self.read(STATUS_C);
            *alarm = None;
        });
        Ok(())
    }
}

macro_rules! define_mc146818 {
    ($node:ident) => {
        pub mod $node {
            use super::*;
            use hermes_dt::nodes::$node as node;
            use hermes_kcore::device::Device;

            static RTC: Mc146818 = Mc146818::new(node::REG_ADDR);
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

hermes_dt::dt_foreach_okay_motorola_mc146818!(define_mc146818);
