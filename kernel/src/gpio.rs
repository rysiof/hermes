//! GPIO ports, as Zephyr's: find a port by its devicetree label, and use it through `GpioPort`.
//!
//! ```ignore
//! let port = hermes::gpio::get("gpio0").unwrap();
//! port.configure(1, PinConfig::output(false))?;
//! port.set(1, true)?;
//! port.configure(3, PinConfig::input())?;
//! port.add_callback(1 << 3, on_edge, 0)?;
//! port.interrupt_configure(3, PinInterrupt::EdgeBoth)?;
//! ```

use hermes_drivers::gpio::GpioRef;
pub use hermes_kcore::gpio::{CallbackId, GpioError, GpioHandler, GpioPort, PinConfig, PinInterrupt, PinMode, Pull};

/// The port with this devicetree label or path, if it's started.
pub fn get(name: &str) -> Option<GpioRef> {
    let device = crate::device::get(name)?;
    device.is_ready().then(|| device.api::<GpioRef>().copied())?
}

#[cfg(CONFIG_GPIO_PL061)]
macro_rules! connect_pl061 {
    ($node:ident) => {
        $crate::irq_connect_shared!(
            hermes_dt::nodes::$node,
            hermes_drivers::gpio::pl061::$node::interrupt,
            0
        );
    };
}

#[cfg(CONFIG_GPIO_PL061)]
hermes_dt::dt_foreach_okay_arm_pl061!(connect_pl061);

/// A line for each pin of `hermes,irq-pins`, the node's first interrupt and as many past it as the pin's number,
/// each to the port's handler with its pin.
#[cfg(CONFIG_GPIO_SIFIVE)]
macro_rules! connect_sifive_gpio {
    ($node:ident) => {
        const _: () = {
            use crate::irq::{Handler, IrqRecord};
            use hermes_dt::nodes::$node as node;
            const PINS: [u32; node::HERMES_IRQ_PINS.len()] = node::HERMES_IRQ_PINS;
            const ONE: IrqRecord = IrqRecord {
                line: node::IRQ,
                priority: node::IRQ_PRIORITY,
                handler: Handler::Shared(hermes_drivers::gpio::sifive::$node::interrupt, 0),
            };
            #[used]
            #[unsafe(link_section = "hermes_irq_records")]
            static RECORDS: [IrqRecord; PINS.len()] = {
                let mut records = [ONE; PINS.len()];
                let mut index = 0;
                while index < PINS.len() {
                    assert!(
                        PINS[index] < node::NGPIOS,
                        "hermes,irq-pins names a pin the port hasn't got"
                    );
                    records[index].line = node::IRQ + PINS[index];
                    records[index].handler = Handler::Shared(
                        hermes_drivers::gpio::sifive::$node::interrupt,
                        PINS[index] as usize,
                    );
                    index += 1;
                }
                records
            };
        };
    };
}

#[cfg(CONFIG_GPIO_SIFIVE)]
hermes_dt::dt_foreach_okay_sifive_gpio0!(connect_sifive_gpio);

/// EXTI's seven interrupts, each to the handler with its place in `line-ranges`, which says what lines it has.
#[cfg(CONFIG_GPIO_STM32)]
mod stm32_exti {
    use hermes_drivers::gpio::stm32::exti_interrupt;
    use hermes_dt::labels::exti as node;

    crate::irq_connect_shared!(line = node::IRQ, priority = node::IRQ_PRIORITY, exti_interrupt, 0);
    crate::irq_connect_shared!(line = node::IRQ_1, priority = node::IRQ_PRIORITY_1, exti_interrupt, 1);
    crate::irq_connect_shared!(line = node::IRQ_2, priority = node::IRQ_PRIORITY_2, exti_interrupt, 2);
    crate::irq_connect_shared!(line = node::IRQ_3, priority = node::IRQ_PRIORITY_3, exti_interrupt, 3);
    crate::irq_connect_shared!(line = node::IRQ_4, priority = node::IRQ_PRIORITY_4, exti_interrupt, 4);
    crate::irq_connect_shared!(line = node::IRQ_5, priority = node::IRQ_PRIORITY_5, exti_interrupt, 5);
    crate::irq_connect_shared!(line = node::IRQ_6, priority = node::IRQ_PRIORITY_6, exti_interrupt, 6);
}
