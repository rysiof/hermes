//! An I2C bus in software only, with models of sensors from `hermes_kcore::sensor::emul` on the end of its
//! wires, as Zephyr's sensor emulators are on its emulated bus. What's tested on this hasn't met a real
//! part, so it's *model*, in the terms of `docs/ZEPHYR_PORT.md`.
//!
//! The parts' interrupt lines go to pins of a simulated GPIO port, if the node's `irq-gpio-path` says
//! which, by `irq-pins`: after every transfer and everything done to the models, each line is driven
//! to where its part has it, so the port interrupts as the part's pin would make it.

use crate::bus::BusLock;
use hermes_kcore::i2c::bitbang::BitBang;
use hermes_kcore::i2c::sim::WireBus;
use hermes_kcore::i2c::{I2cBus, I2cError, I2cMsg};
use hermes_kcore::sensor::emul::Parts;

struct State {
    wires: BitBang<WireBus<Parts>>,
    /// Where each line was last driven to.
    #[cfg_attr(not(CONFIG_GPIO_SIM), allow(dead_code))]
    lines: u32,
}

pub struct Bus {
    inner: BusLock<State>,
    irq_gpio_path: &'static str,
    irq_pins: &'static [u32],
}

impl Bus {
    pub const fn new() -> Self {
        Self::wired("", &[])
    }

    /// With its parts' interrupt lines on these pins of the simulated port at this path.
    pub const fn wired(irq_gpio_path: &'static str, irq_pins: &'static [u32]) -> Self {
        Self {
            inner: BusLock::new(State {
                wires: BitBang::new(WireBus::new(Parts::new())),
                lines: 0,
            }),
            irq_gpio_path,
            irq_pins,
        }
    }

    /// A look at the models, for what the world outside does to them.
    pub fn with_parts<R>(&self, f: impl FnOnce(&mut Parts) -> R) -> Result<R, I2cError> {
        let mut guard = self.inner.lock().ok_or(I2cError::Busy)?;
        let result = f(guard.wires.lines().target());
        self.drive_lines(&mut guard);
        Ok(result)
    }

    /// How many times what's above has broken the bus's rules.
    pub fn violations(&self) -> Result<u32, I2cError> {
        let mut guard = self.inner.lock().ok_or(I2cError::Busy)?;
        Ok(guard.wires.lines().violations())
    }

    /// With the bus held, so that what's driven is always the latest.
    fn drive_lines(&self, state: &mut State) {
        #[cfg(CONFIG_GPIO_SIM)]
        if let Some(port) = crate::gpio::sim::port_at(self.irq_gpio_path) {
            let levels = state.wires.lines().target().interrupt_lines();
            for (at, (level, pin)) in levels.iter().zip(self.irq_pins).enumerate() {
                let bit = 1 << at;
                if (state.lines & bit != 0) != *level {
                    state.lines ^= bit;
                    let _ = port.drive(*pin as u8, *level);
                }
            }
        }
        #[cfg(not(CONFIG_GPIO_SIM))]
        let _ = (state, self.irq_gpio_path, self.irq_pins);
    }
}

impl Default for Bus {
    fn default() -> Self {
        Self::new()
    }
}

impl I2cBus for Bus {
    fn transfer(&self, address: u8, messages: &mut [I2cMsg]) -> Result<(), I2cError> {
        let mut guard = self.inner.lock().ok_or(I2cError::Busy)?;
        let result = guard.wires.transfer(address, messages);
        self.drive_lines(&mut guard);
        result
    }
}

macro_rules! define_sim_sensors {
    ($node:ident) => {
        pub mod $node {
            use super::*;
            use crate::i2c::I2cRef;
            use hermes_dt::nodes::$node as node;

            static IRQ_PINS: [u32; node::IRQ_PINS.len()] = node::IRQ_PINS;
            pub static BUS: Bus = Bus::wired(node::IRQ_GPIO_PATH, &IRQ_PINS);
            static API: I2cRef = &BUS;

            hermes_kcore::device_define!(
                pub DEVICE,
                node = hermes_dt::nodes::$node,
                level = PreKernel1,
                api = &API,
            );
        }
    };
}

hermes_dt::dt_foreach_okay_hermes_sim_sensor_i2c!(define_sim_sensors);
