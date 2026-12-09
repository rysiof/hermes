//! GPIO with no hardware in sight: what a port promises, and the decisions every driver makes the
//! same way. The drivers in `hermes_drivers::gpio` only open registers.
//!
//! Values are logical, as in Zephyr's `gpio_pin_set_dt`: a pin configured active low reads true when
//! its line is low. Interrupts are asked for in the same terms.

pub mod bcm2711;
pub mod latch;
pub mod nrf;
pub mod pca95xx;
pub mod pl061;
pub mod sifive;
pub mod sim;
pub mod stm32;

/// Why a GPIO request failed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum GpioError {
    /// The port has no such pin.
    InvalidPin,
    /// Driving a pin that isn't configured as an output.
    NotOutput,
    /// The hardware can't do this.
    Unsupported,
    /// All the port's callback slots are taken.
    NoCallbackSlot,
    /// That callback isn't registered.
    NoSuchCallback,
    /// What the pin needs is another pin's, as an STM32's EXTI line is; or, for a port on a bus, the bus is
    /// another thread's, and this caller can't wait for it.
    Busy,
    /// The bus the port is on failed.
    Io,
}

/// What pulls a line when nothing drives it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Pull {
    None,
    Up,
    Down,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PinMode {
    Input,
    /// Driven as soon as it's configured, at this logical value.
    Output {
        initial: bool,
    },
}

/// How a pin is to behave.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct PinConfig {
    pub mode: PinMode,
    pub active_low: bool,
    pub pull: Pull,
}

impl PinConfig {
    pub const fn input() -> Self {
        Self {
            mode: PinMode::Input,
            active_low: false,
            pull: Pull::None,
        }
    }

    pub const fn output(initial: bool) -> Self {
        Self {
            mode: PinMode::Output { initial },
            active_low: false,
            pull: Pull::None,
        }
    }

    pub const fn active_low(mut self) -> Self {
        self.active_low = true;
        self
    }

    pub const fn pull(mut self, pull: Pull) -> Self {
        self.pull = pull;
        self
    }
}

/// When a pin interrupts, in logical terms.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PinInterrupt {
    Disabled,
    EdgeToActive,
    EdgeToInactive,
    EdgeBoth,
    LevelActive,
    LevelInactive,
}

/// What a controller's trigger registers want to hear: what a pin's interrupt comes to on the line.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Sense {
    /// Interrupts while the line is at this level.
    Level {
        high: bool,
    },
    /// Interrupts as the line goes to this level.
    Edge {
        high: bool,
    },
    BothEdges,
}

impl PinInterrupt {
    /// `None` if the pin isn't to interrupt at all.
    pub const fn sense(self, active_low: bool) -> Option<Sense> {
        match self {
            PinInterrupt::Disabled => None,
            PinInterrupt::EdgeToActive => Some(Sense::Edge { high: !active_low }),
            PinInterrupt::EdgeToInactive => Some(Sense::Edge { high: active_low }),
            PinInterrupt::EdgeBoth => Some(Sense::BothEdges),
            PinInterrupt::LevelActive => Some(Sense::Level { high: !active_low }),
            PinInterrupt::LevelInactive => Some(Sense::Level { high: active_low }),
        }
    }
}

/// Told which of the pins it asked about interrupted, and the argument it was registered with.
///
/// On real hardware it runs in an interrupt handler, so it mustn't block. A level interrupt keeps
/// coming until something makes the level go away, so a handler for one has to do that or turn the
/// pin's interrupt off.
pub type GpioHandler = fn(pins: u32, arg: usize);

/// Which registration to remove.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct CallbackId(pub u8);

/// A GPIO port, as in Zephyr's `gpio_driver_api`. All of it can be called from a thread or a handler.
pub trait GpioPort {
    fn pin_count(&self) -> u8;
    /// Sets up a pin, and turns its interrupt off, as what that meant may have just changed.
    fn configure(&self, pin: u8, config: PinConfig) -> Result<(), GpioError>;
    /// Drives an output, at a logical value.
    fn set(&self, pin: u8, active: bool) -> Result<(), GpioError>;
    /// An input's logical value, or what an output is being driven to.
    fn get(&self, pin: u8) -> Result<bool, GpioError>;
    fn toggle(&self, pin: u8) -> Result<(), GpioError>;
    /// Sets when the pin interrupts. What happened before this doesn't count.
    fn interrupt_configure(&self, pin: u8, mode: PinInterrupt) -> Result<(), GpioError>;
    /// Calls `handler` when any of `pins` interrupts. A port has a few slots for these.
    fn add_callback(&self, pins: u32, handler: GpioHandler, arg: usize) -> Result<CallbackId, GpioError>;
    fn remove_callback(&self, id: CallbackId) -> Result<(), GpioError>;
}

/// How the pins of one port are configured, which every driver needs to remember.
#[derive(Clone, Copy, Debug)]
pub struct PinTable {
    count: u8,
    outputs: u32,
    active_low: u32,
}

impl PinTable {
    pub const fn new(count: u8) -> Self {
        Self {
            count,
            outputs: 0,
            active_low: 0,
        }
    }

    pub const fn count(&self) -> u8 {
        self.count
    }

    /// The pin's bit, if the port has that pin.
    pub fn mask(&self, pin: u8) -> Result<u32, GpioError> {
        if pin < self.count && pin < 32 {
            Ok(1 << pin)
        } else {
            Err(GpioError::InvalidPin)
        }
    }

    /// Remembers a pin's configuration. Returns the line's level to drive, if it's an output.
    pub fn apply(&mut self, pin: u8, config: PinConfig) -> Result<Option<bool>, GpioError> {
        let mask = self.mask(pin)?;
        if config.active_low {
            self.active_low |= mask;
        } else {
            self.active_low &= !mask;
        }
        Ok(match config.mode {
            PinMode::Input => {
                self.outputs &= !mask;
                None
            }
            PinMode::Output { initial } => {
                self.outputs |= mask;
                Some(initial != config.active_low)
            }
        })
    }

    /// The pin's bit, if it can be driven.
    pub fn output_mask(&self, pin: u8) -> Result<u32, GpioError> {
        let mask = self.mask(pin)?;
        if self.outputs & mask == 0 {
            return Err(GpioError::NotOutput);
        }
        Ok(mask)
    }

    pub fn is_active_low(&self, pin: u8) -> Result<bool, GpioError> {
        Ok(self.active_low & self.mask(pin)? != 0)
    }

    /// Between a logical value and a line's level, which is the same sum either way.
    pub fn line_level(&self, pin: u8, value: bool) -> Result<bool, GpioError> {
        Ok(value != self.is_active_low(pin)?)
    }
}

#[derive(Clone, Copy)]
struct Registration {
    pins: u32,
    handler: GpioHandler,
    arg: usize,
}

/// How many callbacks one port can have, as Hermes doesn't assume a heap.
pub const CALLBACK_SLOTS: usize = 4;

/// Who wants to know about which pins.
#[derive(Clone, Copy)]
pub struct CallbackTable {
    slots: [Option<Registration>; CALLBACK_SLOTS],
}

impl CallbackTable {
    pub const fn new() -> Self {
        Self {
            slots: [None; CALLBACK_SLOTS],
        }
    }

    pub fn add(&mut self, pins: u32, handler: GpioHandler, arg: usize) -> Result<CallbackId, GpioError> {
        let free = self
            .slots
            .iter()
            .position(Option::is_none)
            .ok_or(GpioError::NoCallbackSlot)?;
        self.slots[free] = Some(Registration { pins, handler, arg });
        Ok(CallbackId(free as u8))
    }

    pub fn remove(&mut self, id: CallbackId) -> Result<(), GpioError> {
        let slot = self.slots.get_mut(id.0 as usize).ok_or(GpioError::NoSuchCallback)?;
        slot.take().map(|_| ()).ok_or(GpioError::NoSuchCallback)
    }

    /// What the slot wants called for these pins, if anything. Asked a slot at a time, so that the
    /// handler runs with the port free for it to use, and can remove itself.
    pub fn call_for(&self, slot: usize, pending: u32) -> Option<(GpioHandler, u32, usize)> {
        let registration = (*self.slots.get(slot)?)?;
        let pins = registration.pins & pending;
        (pins != 0).then_some((registration.handler, pins, registration.arg))
    }
}

impl Default for CallbackTable {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Rng;
    use std::vec::Vec;

    fn nothing(_: u32, _: usize) {}

    #[test]
    fn active_low_turns_the_interrupt_around_as_well() {
        use PinInterrupt::*;
        assert_eq!(EdgeToActive.sense(false), Some(Sense::Edge { high: true }));
        assert_eq!(EdgeToActive.sense(true), Some(Sense::Edge { high: false }));
        assert_eq!(EdgeToInactive.sense(false), Some(Sense::Edge { high: false }));
        assert_eq!(EdgeToInactive.sense(true), Some(Sense::Edge { high: true }));
        assert_eq!(LevelActive.sense(true), Some(Sense::Level { high: false }));
        assert_eq!(LevelInactive.sense(true), Some(Sense::Level { high: true }));
        assert_eq!(EdgeBoth.sense(true), Some(Sense::BothEdges));
        assert_eq!(Disabled.sense(true), None);
    }

    #[test]
    fn a_table_refuses_what_a_port_has_not_got() {
        let mut table = PinTable::new(8);
        assert_eq!(table.mask(8), Err(GpioError::InvalidPin));
        assert_eq!(table.apply(8, PinConfig::input()), Err(GpioError::InvalidPin));
        assert_eq!(table.output_mask(3), Err(GpioError::NotOutput));
        assert_eq!(table.apply(3, PinConfig::output(true).active_low()), Ok(Some(false)));
        assert_eq!(table.output_mask(3), Ok(1 << 3));
        assert_eq!(table.apply(3, PinConfig::input()), Ok(None));
        assert_eq!(table.output_mask(3), Err(GpioError::NotOutput));
    }

    #[test]
    fn callbacks_match_a_list_of_who_asked_for_what() {
        let mut rng = Rng::new(0x6770);
        let mut table = CallbackTable::new();
        let mut model: Vec<Option<(u32, usize)>> = std::vec![None; CALLBACK_SLOTS];
        for _ in 0..20_000 {
            if rng.below(2) == 0 {
                let pins = rng.next() as u32;
                let arg = rng.next() as usize;
                match table.add(pins, nothing, arg) {
                    Ok(id) => {
                        assert!(model[id.0 as usize].is_none(), "gave out a slot in use");
                        model[id.0 as usize] = Some((pins, arg));
                    }
                    Err(GpioError::NoCallbackSlot) => assert!(model.iter().all(Option::is_some)),
                    Err(other) => panic!("{other:?}"),
                }
            } else {
                let id = rng.below(CALLBACK_SLOTS as u64 + 1) as usize;
                let expected = model.get(id).is_some_and(Option::is_some);
                assert_eq!(table.remove(CallbackId(id as u8)).is_ok(), expected);
                if expected {
                    model[id] = None;
                }
            }
            let pending = rng.next() as u32;
            for (slot, wanted) in model.iter().enumerate() {
                let found = table.call_for(slot, pending).map(|(_, pins, arg)| (pins, arg));
                let expected = wanted.and_then(|(pins, arg)| (pins & pending != 0).then_some((pins & pending, arg)));
                assert_eq!(found, expected);
            }
        }
    }
}
