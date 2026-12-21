//! PS/2 ports, as Zephyr's `ps2` class: find one by its devicetree label, and write to it, read from it, or
//! have its bytes given to a callback. A keyboard or a mouse on one is an input device, found by
//! `hermes::input::get`, and has its port's callback for itself.
//!
//! ```ignore
//! let port = hermes::ps2::get("ps2_kbd")?;
//! port.config(Some((on_byte, 0)))?;
//! port.write(0xee)?;
//! ```
//!
//! Their drivers are below the kernel, so this is also what connects a controller's interrupts.

pub use hermes_drivers::ps2::Ps2Ref;
pub use hermes_kcore::ps2::{Ps2, Ps2Callback, Ps2Error};

/// The port labelled this in the devicetree, if it's started.
pub fn get(name: &str) -> Option<Ps2Ref> {
    let device = crate::device::get(name)?;
    device.is_ready().then(|| device.api::<Ps2Ref>().copied())?
}

#[cfg(CONFIG_PS2_I8042)]
const _: () = {
    macro_rules! connect {
        ($node:ident) => {
            const _: () = {
                use hermes_drivers::ps2::i8042::$node::on_interrupt;

                /// The second port's line, which takes whatever's there as the first's does.
                fn on_second(_arg: usize) -> hermes_kcore::irq::IrqClaim {
                    on_interrupt();
                    hermes_kcore::irq::IrqClaim::Handled
                }

                $crate::irq_connect!(hermes_dt::nodes::$node, on_interrupt);
                $crate::irq_connect_shared!(
                    line = hermes_dt::nodes::$node::IRQ_1,
                    priority = hermes_dt::nodes::$node::IRQ_PRIORITY_1,
                    on_second,
                    0
                );
            };
        };
    }
    hermes_dt::dt_foreach_okay_intel_i8042!(connect);
};
