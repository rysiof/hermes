//! The PC's 8042 and its two PS/2 ports, through the two I/O ports the devicetree gives. What it's told is
//! `hermes_kcore::ps2::i8042`'s; this is its ports, how long it's waited for, and each of its two ports as a
//! device of the `ps2` class.
//!
//! Everything's done with interrupts masked, as a byte in its output buffer is taken by whoever reads the data
//! port, and a command and its argument are two writes. What's waited for there is waited for by spinning, with
//! nothing else running on this CPU: the controller to take what it's given, which it usually has by the time
//! it's looked at, but up to 20 ms for each write, or change of who's let send, to one that doesn't; and at the
//! start, once, for it to test itself and its ports, up to a second. A reader waiting for a byte only masks
//! them to look.
//!
//! A byte's handed to its callback with the controller let go of, so the callback can write to a port, but
//! with interrupts still masked, by whoever took it, an interrupt or a thread reading the other port. So a
//! thread's never kept from handing on what it's taken by something more urgent, with everything after it
//! waiting too. That bytes come to a callback in order, and one at a time, is `hermes_kcore`'s `deliver`; and
//! that a callback that reads is told it's busy, and doesn't wait a tenth of a second with interrupts masked for
//! a byte nobody's going to take, its `pop`.

use super::{Ps2, Ps2Callback, Ps2Error};
use crate::bus::{IrqCell, SetOnce, busy_wait_us};
use crate::shared::port::{read8, write8};
use hermes_arch::Cpu;
use hermes_arch_api::Arch;
use hermes_kcore::ps2::i8042::{I8042, Port, deliver, reg};
use hermes_kcore::regs::Regs;

/// The data port, and the status and command port.
#[derive(Clone, Copy)]
pub struct Ports {
    data: u16,
    command: u16,
}

impl Regs for Ports {
    fn read(&mut self, offset: usize) -> u32 {
        u32::from(read8(if offset == reg::DATA { self.data } else { self.command }))
    }

    fn write(&mut self, offset: usize, value: u32) {
        write8(if offset == reg::DATA { self.data } else { self.command }, value as u8);
    }
}

/// Between looks at the controller.
const STEP_US: u32 = 50;
/// How long the controller's given to take a byte or to answer: 20 ms, which is what a keyboard has to take one
/// in.
const QUICK_STEPS: u32 = 400;
/// How long all of starting it can wait, its self-test included: a second.
const START_STEPS: u32 = 20_000;
/// How long a reader waits for a byte: 100 ms.
const READ_STEPS: u32 = 2_000;

fn patience(steps: u32) -> impl FnMut() -> bool {
    let mut left = steps;
    move || {
        busy_wait_us(STEP_US);
        left = left.saturating_sub(1);
        left > 0
    }
}

pub struct Controller {
    cell: IrqCell<I8042<Ports>>,
}

impl Controller {
    pub const fn new(data: usize, command: usize) -> Self {
        Self {
            cell: IrqCell::new(I8042::new(Ports {
                data: data as u16,
                command: command as u16,
            })),
        }
    }

    fn start(&self) -> Result<(), Ps2Error> {
        self.cell
            .with(|controller| controller.start(&mut patience(START_STEPS)))
    }

    /// Takes whatever's in the output buffer to where it goes. Either port's interrupt does this, and so does
    /// anyone reading, so it works before interrupts do.
    pub fn deliver(&self) {
        let key = Cpu::irq_lock();
        deliver(Cpu::cpu_id(), |turn| self.cell.with(|controller| controller.take(turn)));
        Cpu::irq_unlock(key);
    }

    /// Bytes thrown away as damaged on the wire, from either port.
    pub fn errors(&self) -> u32 {
        self.cell
            .with(|controller| controller.damaged(Port::First) + controller.damaged(Port::Second))
    }
}

/// One of its ports.
pub struct Channel {
    controller: SetOnce<Controller>,
    port: Port,
}

impl Channel {
    pub const fn new(second: bool) -> Self {
        Self {
            controller: SetOnce::new(),
            port: if second { Port::Second } else { Port::First },
        }
    }

    fn with<T>(&self, f: impl FnOnce(&mut I8042<Ports>, Port) -> Result<T, Ps2Error>) -> Result<T, Ps2Error> {
        let controller = self.controller.get().ok_or(Ps2Error::NoDevice)?;
        controller.cell.with(|controller| f(controller, self.port))
    }

    /// Bytes lost for want of a reader.
    pub fn dropped(&self) -> u32 {
        self.with(|controller, port| Ok(controller.dropped(port))).unwrap_or(0)
    }
}

impl Ps2 for Channel {
    fn config(&self, callback: Option<(Ps2Callback, usize)>) -> Result<(), Ps2Error> {
        self.with(|controller, port| controller.configure(port, callback, &mut patience(QUICK_STEPS)))?;
        // What was waiting for a reader is the callback's now, and no interrupt's coming to say so.
        if let (Some(controller), Some(_)) = (self.controller.get(), callback) {
            controller.deliver();
        }
        Ok(())
    }

    fn write(&self, value: u8) -> Result<(), Ps2Error> {
        self.with(|controller, port| controller.write(port, value, &mut patience(QUICK_STEPS)))
    }

    fn read(&self) -> Result<u8, Ps2Error> {
        let controller = self.controller.get().ok_or(Ps2Error::NoDevice)?;
        for _ in 0..READ_STEPS {
            controller.deliver();
            // Which CPU this is asked with interrupts masked, as a thread can be moved to another between looks.
            if let Some(byte) = self.with(|controller, port| controller.pop(port, Cpu::cpu_id()))? {
                return Ok(byte);
            }
            busy_wait_us(STEP_US);
        }
        Err(Ps2Error::Timeout)
    }

    fn enable_callback(&self) -> Result<(), Ps2Error> {
        self.with(|controller, port| controller.allow(port, true, &mut patience(QUICK_STEPS)))
    }

    fn disable_callback(&self) -> Result<(), Ps2Error> {
        self.with(|controller, port| controller.allow(port, false, &mut patience(QUICK_STEPS)))
    }

    fn damaged(&self) -> u32 {
        self.with(|controller, port| Ok(controller.damaged(port))).unwrap_or(0)
    }
}

macro_rules! define_i8042 {
    ($node:ident) => {
        pub mod $node {
            use super::*;
            use hermes_dt::nodes::$node as node;
            use hermes_kcore::device::Device;

            pub static CONTROLLER: Controller = Controller::new(node::REG_ADDR, node::REG_ADDR_1);
            static API: &'static Controller = &CONTROLLER;

            fn init(_device: &'static Device) -> Result<(), i32> {
                CONTROLLER.start().map_err(super::super::errno)
            }

            /// For either of its two lines.
            pub fn on_interrupt() {
                CONTROLLER.deliver();
            }

            hermes_kcore::device_define!(pub DEVICE, node = node, level = PostKernel, init = init, api = &API);
        }
    };
}

hermes_dt::dt_foreach_okay_intel_i8042!(define_i8042);

macro_rules! define_port {
    ($node:ident) => {
        pub mod $node {
            use super::*;
            use crate::bus::parent_api;
            use crate::ps2::Ps2Ref;
            use hermes_dt::nodes::$node as node;
            use hermes_kcore::device::Device;

            pub static CHANNEL: Channel = Channel::new(node::REG_ADDR != 0);
            static API: Ps2Ref = &CHANNEL;

            fn init(_device: &'static Device) -> Result<(), i32> {
                const ENODEV: i32 = 19;
                let controller = *parent_api::<&'static Controller>(node::PARENT::PATH)?;
                CHANNEL.controller.set(controller);
                // A controller with one port, or a port that failed its test.
                if !CHANNEL.with(|controller, port| Ok(controller.has(port))).unwrap_or(false) {
                    return Err(-ENODEV);
                }
                Ok(())
            }

            hermes_kcore::device_define!(pub DEVICE, node = node, level = PostKernel, init = init, api = &API);
        }
    };
}

hermes_dt::dt_foreach_okay_intel_i8042_port!(define_port);
