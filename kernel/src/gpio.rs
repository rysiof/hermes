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
