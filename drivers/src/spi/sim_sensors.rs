//! An SPI controller in software only, with models of sensors from `hermes_kcore::sensor::emul_spi` on
//! it: a BME280, a LIS3DH and an LSM6DSO, on chip selects 0, 1 and 2. What's tested on this hasn't met
//! a real part, so it's *model*, in the terms of `docs/ZEPHYR_PORT.md`.
//!
//! Chip selects are pins of a GPIO port, at `cs-gpio-path`, which the sensors' drivers move, and the
//! models see: a transaction goes to whichever chip's pin is active, and to nobody, as a violation,
//! if more than one is. The LIS3DH's and LSM6DSO's interrupt lines go to pins of a simulated port, by
//! `irq-gpio-path` and `irq-pins`, driven after every transaction as the parts have them.

use crate::bus::{BusLock, parent_api};
use crate::gpio::GpioRef;
use hermes_kcore::sensor::emul_spi::{CHIPS, SpiParts};
use hermes_kcore::spi::{ChipSelect, SpiConfig, SpiController, SpiError};

struct State {
    parts: SpiParts,
    /// Where each line was last driven to.
    #[cfg_attr(not(CONFIG_GPIO_SIM), allow(dead_code))]
    lines: u32,
}

pub struct Controller {
    inner: BusLock<State>,
    cs_gpio_path: &'static str,
    irq_gpio_path: &'static str,
    irq_pins: &'static [u32],
}

impl Controller {
    pub const fn new(cs_gpio_path: &'static str, irq_gpio_path: &'static str, irq_pins: &'static [u32]) -> Self {
        Self {
            inner: BusLock::new(State {
                parts: SpiParts::new(),
                lines: 0,
            }),
            cs_gpio_path,
            irq_gpio_path,
            irq_pins,
        }
    }

    /// A look at the models, for what the world outside does to them.
    pub fn with_parts<R>(&self, f: impl FnOnce(&mut SpiParts) -> R) -> Result<R, SpiError> {
        let mut guard = self.inner.lock().ok_or(SpiError::Busy)?;
        let result = f(&mut guard.parts);
        self.drive_lines(&mut guard);
        Ok(result)
    }

    /// Transactions that broke the parts' rules.
    pub fn violations(&self) -> Result<u32, SpiError> {
        Ok(self.inner.lock().ok_or(SpiError::Busy)?.parts.violations)
    }

    /// Which chips' selects are active now.
    fn selected(&self) -> u32 {
        let Ok(port) = parent_api::<GpioRef>(self.cs_gpio_path) else {
            return 0;
        };
        (0..CHIPS)
            .filter(|chip| port.get(*chip) == Ok(true))
            .fold(0, |mask, chip| mask | 1 << chip)
    }

    fn drive_lines(&self, state: &mut State) {
        #[cfg(CONFIG_GPIO_SIM)]
        if let Some(port) = crate::gpio::sim::port_at(self.irq_gpio_path) {
            let levels = state.parts.interrupt_lines();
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

    /// The chip select moved, a transaction of `body`, and it moved back.
    fn with_selected(
        &self,
        config: &SpiConfig,
        cs: Option<&dyn ChipSelect>,
        body: impl FnOnce(&mut SpiParts),
    ) -> Result<(), SpiError> {
        if config.frequency == 0 {
            return Err(SpiError::Unsupported);
        }
        let mut guard = self.inner.lock().ok_or(SpiError::Busy)?;
        if let Some(cs) = cs {
            cs.set_active(true)?;
        }
        let active = self.selected();
        guard.parts.select(active, config);
        body(&mut guard.parts);
        guard.parts.deselect();
        let released = cs.map_or(Ok(()), |cs| cs.set_active(false));
        self.drive_lines(&mut guard);
        released
    }
}

impl SpiController for Controller {
    fn transfer(
        &self,
        config: &SpiConfig,
        cs: Option<&dyn ChipSelect>,
        command: &[u8],
        out: &[u8],
        input: &mut [u8],
    ) -> Result<(), SpiError> {
        self.with_selected(config, cs, |parts| {
            for byte in command.iter().chain(out) {
                parts.exchange(*byte);
            }
            for byte in input {
                *byte = parts.exchange(0);
            }
        })
    }

    fn transceive(
        &self,
        config: &SpiConfig,
        cs: Option<&dyn ChipSelect>,
        tx: &[u8],
        rx: &mut [u8],
    ) -> Result<(), SpiError> {
        self.with_selected(config, cs, |parts| {
            for at in 0..tx.len().max(rx.len()) {
                let back = parts.exchange(tx.get(at).copied().unwrap_or(0));
                if let Some(slot) = rx.get_mut(at) {
                    *slot = back;
                }
            }
        })
    }
}

macro_rules! define_sim_sensor_spi {
    ($node:ident) => {
        pub mod $node {
            use super::*;
            use crate::spi::SpiRef;
            use hermes_dt::nodes::$node as node;

            static IRQ_PINS: [u32; node::IRQ_PINS.len()] = node::IRQ_PINS;
            pub static CONTROLLER: Controller = Controller::new(node::CS_GPIO_PATH, node::IRQ_GPIO_PATH, &IRQ_PINS);
            static API: SpiRef = &CONTROLLER;

            hermes_kcore::device_define!(
                pub DEVICE,
                node = hermes_dt::nodes::$node,
                level = PreKernel1,
                api = &API,
            );
        }
    };
}

hermes_dt::dt_foreach_okay_hermes_sim_sensor_spi!(define_sim_sensor_spi);
