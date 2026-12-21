//! The PC's 8042 and its two PS/2 ports, through the two I/O ports the devicetree gives. What it's told is
//! `hermes_kcore::ps2::i8042`'s; this is its ports, how long it's waited for, and each of its two ports as a
//! device of the `ps2` class.
//!
//! Everything's done with interrupts masked, as a byte in its output buffer is taken by whoever reads the data
//! port, and a command and its argument are two writes. Nothing waits there but for the controller to take a
//! byte, which is quick, and at the start for it to test itself. A byte for a callback is handed over after,
//! with interrupts as they were.

use super::{Ps2, Ps2Callback, Ps2Error};
use crate::bus::{IrqCell, SetOnce, busy_wait_us};
use crate::shared::port::{read8, write8};
use hermes_kcore::ps2::i8042::{I8042, Port, reg};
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
        while let Some((callback, arg, byte)) = self.cell.with(|controller| controller.take()) {
            callback(arg, byte);
        }
    }

    /// Bytes thrown away as damaged on the wire.
    pub fn errors(&self) -> u32 {
        self.cell.with(|controller| controller.errors())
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
        self.with(|controller, port| controller.configure(port, callback, &mut patience(QUICK_STEPS)))
    }

    fn write(&self, value: u8) -> Result<(), Ps2Error> {
        self.with(|controller, port| controller.write(port, value, &mut patience(QUICK_STEPS)))
    }

    fn read(&self) -> Result<u8, Ps2Error> {
        let controller = self.controller.get().ok_or(Ps2Error::NoDevice)?;
        for _ in 0..READ_STEPS {
            controller.deliver();
            if let Some(byte) = self.with(|controller, port| controller.pop(port))? {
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
