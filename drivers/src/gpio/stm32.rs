//! STM32's GPIO ports, `st,stm32-gpio`, as Zephyr's `gpio_stm32`, with their pins' interrupts from EXTI and SYSCFG,
//! `st,stm32-exti`, as Zephyr's `intc_exti_stm32`. All their decisions are `hermes_kcore::gpio::stm32`'s.
//!
//! A port is clocked by its bit of the pin controller's `clock-gate`, by its place among the ports, and the
//! pin controller is its parent. EXTI's sixteen GPIO lines come in on seven of the NVIC's, as `line-ranges`
//! has them: a handler takes what's pending on its lines and calls each port whose pins they are, which
//! is what SYSCFG was told. See `hermes::gpio`.

use crate::bus::{IrqCell, Mmio, SetOnce};
use crate::soc::stm32;
use hermes_dt::labels::{exti as exti_node, pinctrl};
use hermes_kcore::gpio::stm32::{Exti, GPIO_LINES, PINS, Stm32Gpio};
use hermes_kcore::gpio::{CALLBACK_SLOTS, CallbackId, GpioError, GpioHandler, GpioPort, PinConfig, PinInterrupt};
use hermes_kcore::irq::IrqClaim;

const PORT_STRIDE: usize = 0x400;
/// Ports A to K, the most any of the series has.
const MAX_PORTS: usize = 11;

const _: () = assert!(
    exti_node::LINE_RANGES.len() == 14,
    "the handlers below are for EXTI's seven GPIO interrupts, as line-ranges gives them"
);

static EXTI: IrqCell<Exti<Mmio, Mmio>> = IrqCell::new(Exti::new(
    Mmio(exti_node::REG_ADDR),
    Mmio(exti_node::HERMES_SYSCFG as usize),
));

/// Each port that's started, by its number, for EXTI's handlers to find.
static PORTS: [SetOnce<Port>; MAX_PORTS] = [const { SetOnce::new() }; MAX_PORTS];

pub struct Port {
    inner: IrqCell<Stm32Gpio<Mmio>>,
    /// A is 0: what SYSCFG's EXTICR says, and the bit of its clock.
    index: u8,
}

impl Port {
    pub const fn new(base: usize) -> Self {
        assert!(
            base >= pinctrl::REG_ADDR && (base - pinctrl::REG_ADDR) / PORT_STRIDE < MAX_PORTS,
            "an st,stm32-gpio port has to be one of its pin controller's"
        );
        Self {
            inner: IrqCell::new(Stm32Gpio::new(Mmio(base))),
            index: ((base - pinctrl::REG_ADDR) / PORT_STRIDE) as u8,
        }
    }

    pub fn init(&'static self) {
        stm32::clock_enable(pinctrl::CLOCK_GATE, 1 << self.index);
        PORTS[usize::from(self.index)].set(self);
    }

    fn call(&self, pins: u32) {
        for slot in 0..CALLBACK_SLOTS {
            // Out of the cell, as what's called may well use the port.
            if let Some((handler, pins, arg)) = self.inner.with(|port| port.call_for(slot, pins)) {
                handler(pins, arg);
            }
        }
    }
}

impl GpioPort for Port {
    fn pin_count(&self) -> u8 {
        PINS
    }

    /// Its interrupt off first, so that a level it's now given isn't taken for an edge on the way.
    fn configure(&self, pin: u8, config: PinConfig) -> Result<(), GpioError> {
        if pin >= PINS {
            return Err(GpioError::InvalidPin);
        }
        EXTI.with(|exti| exti.configure(pin, self.index, None))?;
        self.inner.with(|port| port.configure(pin, config))
    }

    fn set(&self, pin: u8, active: bool) -> Result<(), GpioError> {
        self.inner.with(|port| port.set(pin, active))
    }

    fn get(&self, pin: u8) -> Result<bool, GpioError> {
        self.inner.with(|port| port.get(pin))
    }

    fn toggle(&self, pin: u8) -> Result<(), GpioError> {
        self.inner.with(|port| port.toggle(pin))
    }

    fn interrupt_configure(&self, pin: u8, mode: PinInterrupt) -> Result<(), GpioError> {
        let sense = self.inner.with(|port| port.sense(pin, mode))?;
        EXTI.with(|exti| exti.configure(pin, self.index, sense))
    }

    fn add_callback(&self, pins: u32, handler: GpioHandler, arg: usize) -> Result<CallbackId, GpioError> {
        self.inner.with(|port| port.add_callback(pins, handler, arg))
    }

    fn remove_callback(&self, id: CallbackId) -> Result<(), GpioError> {
        self.inner.with(|port| port.remove_callback(id))
    }
}

/// EXTI's `range`th interrupt, whose lines `line-ranges` gives: what's pending on them, to the ports whose pins
/// they are.
pub fn exti_interrupt(range: usize) -> IrqClaim {
    let first = exti_node::LINE_RANGES[range * 2];
    let count = exti_node::LINE_RANGES[range * 2 + 1];
    let lines = ((1u32 << count) - 1) << first;
    let (pending, owners) = EXTI.with(|exti| {
        let pending = exti.take_pending(lines);
        let mut owners = [None; GPIO_LINES];
        for (line, owner) in owners.iter_mut().enumerate() {
            *owner = exti.owner(line as u8);
        }
        (pending, owners)
    });
    if pending == 0 {
        return IrqClaim::NotMine;
    }
    for (index, port) in PORTS.iter().enumerate() {
        let pins = (0..GPIO_LINES)
            .filter(|&line| pending & 1 << line != 0 && owners[line] == Some(index as u8))
            .fold(0, |pins, line| pins | 1 << line);
        if pins != 0
            && let Some(port) = port.get()
        {
            port.call(pins);
        }
    }
    IrqClaim::Handled
}

pub mod exti {
    use super::*;

    /// SYSCFG's clock, and every GPIO line off.
    fn init(_device: &'static hermes_kcore::device::Device) -> Result<(), i32> {
        stm32::clock_enable(exti_node::CLOCK_GATE[0], exti_node::CLOCK_GATE[1]);
        EXTI.with(Exti::init);
        Ok(())
    }

    hermes_kcore::device_define!(
        pub DEVICE,
        node = hermes_dt::labels::exti,
        level = PreKernel1,
        init = init,
    );
}

macro_rules! define_stm32_gpio {
    ($node:ident) => {
        pub mod $node {
            use super::*;
            use crate::gpio::GpioRef;
            use hermes_dt::nodes::$node as node;
            use hermes_kcore::device::Device;

            pub static PORT: Port = Port::new(node::REG_ADDR);
            static API: GpioRef = &PORT;

            fn init(_device: &'static Device) -> Result<(), i32> {
                PORT.init();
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

hermes_dt::dt_foreach_okay_st_stm32_gpio!(define_stm32_gpio);
