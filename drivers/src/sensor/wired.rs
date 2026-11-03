//! A sensor written over `hermes_kcore::sensor::transport`, as its devicetree node puts it: on the I2C
//! bus or SPI controller it's under, whichever that is, and with its interrupt line on a GPIO pin if
//! the node says which. This is where triggers and timestamped reads get to a part.
//!
//! The node's properties, past `reg`: `cs-gpio-path`, the port whose pin `reg` is the chip select, on
//! SPI, for a controller that doesn't move one itself; `spi-max-frequency`; and `irq-gpio-path` and
//! `irq-pin` for the part's INT1, active high, as it is from reset.

use crate::bus::{BusLock, IrqCell, parent_api};
use crate::gpio::GpioRef;
use crate::i2c::{I2cError, I2cRef};
use hermes_kcore::sensor::read::{self, Decoder};
use hermes_kcore::sensor::transport::{I2cRegisters, RegisterPart, SpiRegisters, Transport};
use hermes_kcore::sensor::trigger::TriggerKind;
use hermes_kcore::sensor::{Attribute, Channel, Sensor, SensorError, SensorValue, Trigger, TriggerSink};
#[cfg(CONFIG_SPI)]
use hermes_kcore::spi::{ChipSelect, GpioChipSelect, SpiConfig, SpiMode};

unsafe extern "Rust" {
    /// Uptime in nanoseconds, by the kernel's clock. Can be called from a handler.
    safe fn hermes_sensor_now_ns() -> u64;
}

const ENODEV: i32 = 19;
const EIO: i32 = 5;

#[derive(Clone, Copy)]
enum Wiring {
    I2c {
        bus: I2cRef,
        address: u8,
    },
    #[cfg(CONFIG_SPI)]
    Spi {
        controller: crate::spi::SpiRef,
        config: SpiConfig,
        cs: Option<(GpioRef, u8)>,
    },
}

struct Inner<P> {
    part: P,
    wiring: Option<Wiring>,
}

/// The interrupt line, and when it last came.
struct Line {
    slot: Option<u8>,
    at_ns: Option<u64>,
}

/// Who's told of each kind of trigger, and the channel they asked about.
type Sinks = [Option<(Channel, &'static dyn TriggerSink)>; TriggerKind::ALL.len()];

pub struct Wired<P> {
    inner: BusLock<Inner<P>>,
    line: IrqCell<Line>,
    sinks: IrqCell<Sinks>,
}

/// Where a node says its part is, and what's wired to it.
pub struct Placement {
    pub parent: &'static str,
    pub reg: u8,
    pub cs_gpio_path: &'static str,
    pub spi_max_frequency: u32,
    pub irq_gpio_path: &'static str,
    pub irq_pin: u8,
    /// What the interrupt line calls: the node's own, which calls `interrupted`.
    pub on_irq: crate::gpio::GpioHandler,
}

impl<P: RegisterPart + Send + 'static> Wired<P> {
    pub const fn new(part: P) -> Self {
        Self {
            inner: BusLock::new(Inner { part, wiring: None }),
            line: IrqCell::new(Line {
                slot: None,
                at_ns: None,
            }),
            sinks: IrqCell::new([None; TriggerKind::ALL.len()]),
        }
    }

    fn wiring(placement: &Placement) -> Result<Wiring, i32> {
        if let Ok(bus) = parent_api::<I2cRef>(placement.parent) {
            return Ok(Wiring::I2c {
                bus: *bus,
                address: placement.reg,
            });
        }
        #[cfg(CONFIG_SPI)]
        if let Ok(controller) = parent_api::<crate::spi::SpiRef>(placement.parent) {
            let cs = if placement.cs_gpio_path.is_empty() {
                None
            } else {
                let port = *parent_api::<GpioRef>(placement.cs_gpio_path)?;
                // Not selected to begin with, which is high.
                port.configure(placement.reg, hermes_kcore::gpio::PinConfig::output(false).active_low())
                    .map_err(|_| -EIO)?;
                Some((port, placement.reg))
            };
            // Each of these parts takes modes 0 and 3, and 3 is what Zephyr's drivers use.
            let config = SpiConfig::new(placement.spi_max_frequency).mode(SpiMode::Mode3);
            return Ok(Wiring::Spi {
                controller: *controller,
                config,
                cs,
            });
        }
        Err(-ENODEV)
    }

    /// Finds what it's on, checks it's what it should be, and wires up its interrupt line.
    pub fn start(&'static self, placement: &Placement) -> Result<(), i32> {
        let wiring = Self::wiring(placement)?;
        self.inner.lock().ok_or(-EIO)?.wiring = Some(wiring);
        self.with(|part, regs| part.init(regs)).map_err(|_| -EIO)?;
        if !placement.irq_gpio_path.is_empty() {
            self.wire_line(placement)?;
        }
        Ok(())
    }

    #[cfg(CONFIG_SENSOR_TRIGGER)]
    fn wire_line(&'static self, placement: &Placement) -> Result<(), i32> {
        use hermes_kcore::gpio::{PinConfig, PinInterrupt};
        let port = *parent_api::<GpioRef>(placement.irq_gpio_path)?;
        let slot = super::trigger::register(self).ok_or(-EIO)?;
        self.line.with(|line| line.slot = Some(slot));
        let pin = placement.irq_pin;
        port.configure(pin, PinConfig::input()).map_err(|_| -EIO)?;
        port.add_callback(1 << pin, placement.on_irq, 0).map_err(|_| -EIO)?;
        // On the way up only: what each trigger latches keeps it up until it's been seen to, and
        // seeing to it brings it down, ready for the next.
        port.interrupt_configure(pin, PinInterrupt::EdgeToActive)
            .map_err(|_| -EIO)
    }

    #[cfg(not(CONFIG_SENSOR_TRIGGER))]
    fn wire_line(&'static self, _placement: &Placement) -> Result<(), i32> {
        Ok(())
    }

    /// The part's interrupt, in its handler: when, and that it wants seeing to. Nothing else, as
    /// the part's on a bus.
    pub fn interrupted(&self) {
        let now = hermes_sensor_now_ns();
        let slot = self.line.with(|line| {
            line.at_ns = Some(now);
            line.slot
        });
        #[cfg(CONFIG_SENSOR_TRIGGER)]
        if let Some(slot) = slot {
            super::trigger::raise(slot);
        }
        #[cfg(not(CONFIG_SENSOR_TRIGGER))]
        let _ = slot;
    }

    fn with<R>(&self, f: impl FnOnce(&mut P, &dyn Transport) -> Result<R, SensorError>) -> Result<R, SensorError> {
        let mut inner = self.inner.lock().ok_or(SensorError::Bus(I2cError::Busy))?;
        let Inner { part, wiring } = &mut *inner;
        let style = part.style();
        match wiring.ok_or(SensorError::Bus(I2cError::Device))? {
            Wiring::I2c { bus, address } => f(part, &I2cRegisters { bus, address, style }),
            #[cfg(CONFIG_SPI)]
            Wiring::Spi { controller, config, cs } => {
                let select = cs.map(|(port, pin)| GpioChipSelect { port, pin });
                let regs = SpiRegisters {
                    controller,
                    config,
                    cs: select.as_ref().map(|cs| cs as &dyn ChipSelect),
                    style,
                };
                f(part, &regs)
            }
        }
    }
}

#[cfg(CONFIG_SENSOR_TRIGGER)]
impl<P: RegisterPart + Send + 'static> super::trigger::Deferred for Wired<P> {
    /// In the work queue's thread: asks the part what it was, which clears what it latched, and
    /// tells whoever wanted to know of each.
    fn run(&'static self) {
        let Ok(fired) = self.with(|part, regs| part.pending(regs)) else {
            return;
        };
        let at = self.line.with(|line| line.at_ns).unwrap_or_else(hermes_sensor_now_ns);
        for kind in fired.iter() {
            if let Some((channel, sink)) = self.sinks.with(|sinks| sinks[kind.index()]) {
                let event = hermes_kcore::sensor::TriggerEvent {
                    trigger: Trigger::new(kind, channel),
                    timestamp_ns: at,
                };
                sink.triggered(self, event);
            }
        }
    }
}

impl<P: RegisterPart + Send + 'static> Sensor for Wired<P> {
    fn fetch(&self) -> Result<(), SensorError> {
        // An interrupt's time is for the next read, and this is a read of its own.
        self.line.with(|line| line.at_ns = None);
        self.with(|part, regs| part.fetch(regs))
    }

    fn get(&self, channel: Channel) -> Result<SensorValue, SensorError> {
        self.with(|part, _| part.get(channel))
    }

    fn set_attribute(&self, channel: Channel, attribute: Attribute, value: SensorValue) -> Result<(), SensorError> {
        self.with(|part, regs| part.set_attribute(regs, channel, attribute, value))
    }

    fn get_attribute(&self, channel: Channel, attribute: Attribute) -> Result<SensorValue, SensorError> {
        self.with(|part, regs| part.get_attribute(regs, channel, attribute))
    }

    fn trigger_set(&self, trigger: Trigger, sink: Option<&'static dyn TriggerSink>) -> Result<(), SensorError> {
        if self.line.with(|line| line.slot.is_none()) {
            // No line, or no triggers built.
            return Err(SensorError::NotSupported);
        }
        let index = trigger.kind.index();
        match sink {
            Some(sink) => {
                // Who to tell goes in first, as the line can come up as soon as the part's told.
                let before = self.sinks.with(|sinks| sinks[index].replace((trigger.channel, sink)));
                let enabled = self.with(|part, regs| part.enable_trigger(regs, trigger.kind, true));
                if enabled.is_err() {
                    self.sinks.with(|sinks| sinks[index] = before);
                }
                enabled
            }
            None => {
                let disabled = self.with(|part, regs| part.enable_trigger(regs, trigger.kind, false));
                self.sinks.with(|sinks| sinks[index] = None);
                disabled
            }
        }
    }

    fn read(&self, buffer: &mut [u8]) -> Result<usize, SensorError> {
        self.with(|part, regs| {
            // Taken under the part's lock, so that an interrupt's time goes with the read after it.
            let interrupt = self.line.with(|line| line.at_ns.take());
            read::encode(part, regs, buffer, interrupt, hermes_sensor_now_ns())
        })
    }

    fn decoder(&self) -> Option<&'static dyn Decoder> {
        self.inner.lock()?.part.decoder()
    }
}

/// Defines a `Wired` sensor for each enabled node of a compatible.
macro_rules! define_wired {
    ($config:meta, $module:ident, $foreach:ident, $kind:ty, $make:expr) => {
        #[cfg($config)]
        pub mod $module {
            macro_rules! define {
                ($node:ident) => {
                    pub mod $node {
                        use hermes_dt::nodes::$node as node;
                        use hermes_kcore::device::Device;

                        pub static SENSOR: crate::sensor::wired::Wired<$kind> = crate::sensor::wired::Wired::new($make);
                        static API: crate::sensor::SensorRef = &SENSOR;

                        fn on_irq(_pins: u32, _arg: usize) {
                            SENSOR.interrupted();
                        }

                        fn init(_device: &'static Device) -> Result<(), i32> {
                            SENSOR.start(&crate::sensor::wired::Placement {
                                parent: node::PARENT::PATH,
                                reg: node::REG_ADDR as u8,
                                cs_gpio_path: node::CS_GPIO_PATH,
                                spi_max_frequency: node::SPI_MAX_FREQUENCY,
                                irq_gpio_path: node::IRQ_GPIO_PATH,
                                irq_pin: node::IRQ_PIN as u8,
                                on_irq,
                            })
                        }

                        hermes_kcore::device_define!(
                            pub DEVICE,
                            node = hermes_dt::nodes::$node,
                            level = PostKernel,
                            init = init,
                            api = &API,
                        );
                    }
                };
            }
            hermes_dt::$foreach!(define);
        }
    };
}

pub(crate) use define_wired;
