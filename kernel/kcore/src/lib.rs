//! The kernel's decisions, with no hardware in sight.
//!
//! Everything here is safe code over integer thread IDs, so it builds once, runs
//! on the host, and stays independent of the architecture, Kconfig and devicetree.
//! Capacities arrive as const generics. The kernel proper holds the state and
//! applies what this crate decides.
#![no_std]
#![forbid(unsafe_code)]
// Tests drop borrowing disks to end the borrow, which is the point, even with no Drop to run.
#![cfg_attr(test, allow(clippy::drop_non_drop))]

pub mod adc;
pub mod audio;
pub mod base64;
pub mod bbram;
pub mod bitarray;
pub mod bluetooth;
pub mod buf;
pub mod cache;
pub mod calendar;
pub mod can;
pub mod clock;
pub mod clock_control;
pub mod cobs;
pub mod coredump;
pub mod counter;
pub mod cpu_freq;
pub mod cpu_load;
pub mod crc;
pub mod crypto;
pub mod ctf;
pub mod dac;
pub mod device;
pub mod display;
pub mod dma;
pub mod ds1307;
pub mod dsp;
pub mod eeprom;
pub mod elf;
pub mod entropy;
pub mod esc;
pub mod ethercat;
pub mod ethernet;
pub mod failsafe;
pub mod fs;
pub mod fuel_gauge;
pub mod fw_cfg;
pub mod gdbstub;
pub mod getopt;
pub mod gnss;
pub mod gpio;
pub mod hash;
pub mod hash_map;
pub mod hawkbit;
pub mod heap;
pub mod hex;
pub mod i2c;
pub mod ieee802154;
pub mod input;
pub mod ipc_service;
pub mod irq;
pub mod ivshmem;
pub mod json;
pub mod lin;
pub mod list;
pub mod log;
pub mod lwm2m;
pub mod mavlink;
pub mod mbox;
pub mod mdio;
pub mod mem;
pub mod mem_blocks;
pub mod metairq;
pub mod min_heap;
pub mod modbus;
pub mod modem;
pub mod net;
pub mod onoff;
pub mod opcua;
pub mod otp;
pub mod pagetable;
pub mod paging;
pub mod pcie;
pub mod pm;
pub mod poll;
pub mod preempt;
pub mod ps2;
pub mod ptp;
pub mod pwm;
pub mod qdec;
pub mod random;
pub mod rb;
pub mod rc;
pub mod regs;
pub mod regulator;
pub mod reset;
pub mod retained;
pub mod retention;
pub mod riscv_gstage;
pub mod riscv_sv;
pub mod rtio;
pub mod sched;
pub mod sensor;
pub mod settings;
pub mod shell;
pub mod short_descriptor;
pub mod smf;
pub mod smp;
pub mod spi;
#[cfg(target_has_atomic = "ptr")]
pub mod spin;
pub mod stackwalk;
pub mod stellaris_uart;
pub mod stm32_clock;
pub mod storage;
pub mod sync;
pub mod syscon;
pub mod task_wdt;
pub mod telemetry;
pub mod thread_usage;
pub mod timeout;
pub mod timeutil;
pub mod timing;
pub mod tpm;
pub mod trace;
pub mod uart;
pub mod usb;
pub mod usbd;
pub mod utf8;
pub mod uuid;
pub mod virtio;
pub mod vmem;
pub mod watchdog;
pub mod winstream;
pub mod work;
pub mod xtensa_mmu;
pub mod zbus;

#[cfg(test)]
extern crate std;

#[cfg(test)]
mod testutil;

/// Index of a thread in the kernel's static thread table.
#[derive(Clone, Copy, PartialEq, Eq, Debug, PartialOrd, Ord, Hash)]
pub struct ThreadId(pub u16);

impl ThreadId {
    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

/// Scheduling priority. Lower values run first.
pub type Priority = u8;

/// An absolute time in ticks.
pub type Instant = u64;

/// What a scheduler knows about a thread.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ThreadParams {
    pub priority: Priority,
    /// Earliest-deadline-first schedulers order equal priorities by this.
    pub deadline: Option<Instant>,
}

impl ThreadParams {
    pub const fn priority(priority: Priority) -> Self {
        Self {
            priority,
            deadline: None,
        }
    }
}
