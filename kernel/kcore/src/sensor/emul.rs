//! The parts this has no real model of, on the simulated bus, as Zephyr's sensor emulators are on its
//! emulated one: each is written from its datasheet and is picky about what's asked of it, and they
//! go on the same wires as everything else on a simulated bus does. The same hand wrote these and the
//! drivers, though, so **passing against them doesn't say a driver works on a real part**.

use crate::i2c::bitbang::BitBang;
use crate::i2c::sim::{I2cTarget, WireBus};
use crate::i2c::{I2cBus, I2cError, I2cMsg};
use core::cell::RefCell;

/// A part that's a file of 8-bit registers with a pointer, which is most.
pub trait RegisterModel {
    /// Whether to go on to the next register. Some only do if asked to.
    fn advance(&self, _pointer: u8, _first_byte: u8) -> bool {
        true
    }
    /// Where the pointer goes after a byte, if it's moving on. Some go round a few registers.
    fn next(&self, pointer: u8, increment: bool) -> u8 {
        if increment { pointer.wrapping_add(1) } else { pointer }
    }
    fn read_register(&mut self, register: u8) -> u8;
    fn write_register(&mut self, register: u8, value: u8);
    /// One access is over.
    fn stopped(&mut self) {}
    /// Whether it says anything at all to being addressed now.
    fn ready(&mut self) -> bool {
        true
    }
}

/// A `RegisterModel` on the wires: the first byte written sets the pointer, and the rest go or come
/// from there.
pub struct RegisterTarget<M> {
    pub model: M,
    address: u8,
    pointer: u8,
    first: u8,
    fresh: bool,
}

impl<M: RegisterModel> RegisterTarget<M> {
    pub const fn new(model: M, address: u8) -> Self {
        Self {
            model,
            address,
            pointer: 0,
            first: 0,
            fresh: false,
        }
    }

    fn step(&mut self) {
        let increment = self.model.advance(self.pointer, self.first);
        self.pointer = self.model.next(self.pointer, increment);
    }
}

impl<M: RegisterModel> I2cTarget for RegisterTarget<M> {
    fn matches(&self, address: u8) -> bool {
        address == self.address
    }

    fn start(&mut self, _address: u8, read: bool) -> bool {
        self.fresh = !read;
        self.model.ready()
    }

    fn write(&mut self, byte: u8) -> bool {
        if self.fresh {
            self.fresh = false;
            self.first = byte;
            self.pointer = byte;
        } else {
            self.model.write_register(self.pointer, byte);
            self.step();
        }
        true
    }

    fn read(&mut self) -> u8 {
        let value = self.model.read_register(self.pointer);
        self.step();
        value
    }

    fn read_done(&mut self, _acknowledged: bool) {}

    fn end(&mut self, stopped: bool) {
        if stopped {
            self.model.stopped();
        }
    }
}

/// The parts `hermes,sim-sensor-i2c` has on it.
pub struct Parts {
    pub bme280: RegisterTarget<super::bme280::Emul>,
    pub lis3dh: RegisterTarget<super::lis3dh::Emul>,
    pub ina219: RegisterTarget<super::ina219::Emul>,
    pub sht3x: super::sht3x::Emul,
    pub gauge: crate::fuel_gauge::SbsEmul,
    pub charger: crate::fuel_gauge::SbsEmul,
    selected: Option<u8>,
}

pub const BME280_ADDRESS: u8 = 0x76;
pub const LIS3DH_ADDRESS: u8 = 0x18;
pub const INA219_ADDRESS: u8 = 0x40;
pub const SHT3X_ADDRESS: u8 = 0x44;
pub const GAUGE_ADDRESS: u8 = 0x0b;
pub const CHARGER_ADDRESS: u8 = 0x09;

impl Parts {
    pub const fn new() -> Self {
        Self {
            bme280: RegisterTarget::new(super::bme280::Emul::new(), BME280_ADDRESS),
            lis3dh: RegisterTarget::new(super::lis3dh::Emul::new(), LIS3DH_ADDRESS),
            ina219: RegisterTarget::new(super::ina219::Emul::new(), INA219_ADDRESS),
            sht3x: super::sht3x::Emul::new(SHT3X_ADDRESS),
            gauge: crate::fuel_gauge::SbsEmul::new(GAUGE_ADDRESS),
            charger: crate::fuel_gauge::SbsEmul::new(CHARGER_ADDRESS),
            selected: None,
        }
    }

    fn with_selected<R>(&mut self, default: R, f: impl FnOnce(&mut dyn I2cTarget) -> R) -> R {
        match self.selected {
            Some(BME280_ADDRESS) => f(&mut self.bme280),
            Some(LIS3DH_ADDRESS) => f(&mut self.lis3dh),
            Some(INA219_ADDRESS) => f(&mut self.ina219),
            Some(SHT3X_ADDRESS) => f(&mut self.sht3x),
            Some(GAUGE_ADDRESS) => f(&mut self.gauge),
            Some(CHARGER_ADDRESS) => f(&mut self.charger),
            _ => default,
        }
    }
}

impl Parts {
    /// The INT1 pins of those that have one, which is the LIS3DH's.
    pub fn interrupt_lines(&self) -> [bool; 1] {
        [self.lis3dh.model.int1()]
    }
}

impl Default for Parts {
    fn default() -> Self {
        Self::new()
    }
}

impl I2cTarget for Parts {
    fn matches(&self, address: u8) -> bool {
        matches!(
            address,
            BME280_ADDRESS | LIS3DH_ADDRESS | INA219_ADDRESS | SHT3X_ADDRESS | GAUGE_ADDRESS | CHARGER_ADDRESS
        )
    }

    fn start(&mut self, address: u8, read: bool) -> bool {
        self.selected = Some(address);
        self.with_selected(false, |target| target.start(address, read))
    }

    fn write(&mut self, byte: u8) -> bool {
        self.with_selected(false, |target| target.write(byte))
    }

    fn read(&mut self) -> u8 {
        self.with_selected(0xff, |target| target.read())
    }

    fn read_done(&mut self, acknowledged: bool) {
        self.with_selected((), |target| target.read_done(acknowledged));
    }

    fn end(&mut self, stopped: bool) {
        self.with_selected((), |target| target.end(stopped));
    }
}

/// `Parts` on wires, as a test on the host wants it.
pub struct HostBus<T>(pub RefCell<BitBang<WireBus<T>>>);

impl<T: I2cTarget> HostBus<T> {
    pub fn new(target: T) -> Self {
        Self(RefCell::new(BitBang::new(WireBus::new(target))))
    }

    pub fn target<R>(&self, f: impl FnOnce(&mut T) -> R) -> R {
        f(self.0.borrow_mut().lines().target())
    }
}

impl<T: I2cTarget> I2cBus for HostBus<T> {
    fn transfer(&self, address: u8, messages: &mut [I2cMsg]) -> Result<(), I2cError> {
        self.0.borrow_mut().transfer(address, messages)
    }
}
