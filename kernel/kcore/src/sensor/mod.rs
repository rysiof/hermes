//! Sensors, as Zephyr's class has them: `fetch` takes a sample of everything the part measures, and
//! `get` says what that sample was on a channel, in that channel's unit. Parts are generic over an I2C
//! bus, so they all run on the host. The drivers in `hermes_drivers::sensor` put each on its bus.
//!
//! | Part | Against | So it's |
//! |---|---|---|
//! | `tmp105`, `tmp421`, `lsm303` | QEMU's models, on a real I2C controller's model | *runs* |
//! | `bme280`, `lis3dh`, `sht3x`, `ina219` | `emul`'s models of them, written by the same hand | *model* |
//! | `lsm6dso` | `lsm6dso::Emul`, the same | *model* |
//!
//! Past `fetch` and `get`, as Zephyr's class has grown: `trigger` for interrupts the part raises,
//! `read` for raw buffers with timestamps, batched from a FIFO, that a `Decoder` makes values of
//! later, and `transport` for parts that can be on I2C or SPI. `fusion` makes an attitude of an IMU's.

pub mod bme280;
pub mod dps310;
pub mod emul;
pub mod emul_spi;
pub mod fusion;
pub mod ina219;
pub mod lis3dh;
pub mod lsm303;
pub mod lsm6dso;
pub mod read;
pub mod sht3x;
pub mod tmp105;
pub mod tmp421;
pub mod transport;
pub mod trigger;

use crate::i2c::{I2cBus, I2cError};
use crate::spi::SpiError;
pub use read::{Decoder, Frame};
pub use trigger::{Trigger, TriggerEvent, TriggerKind, TriggerSink};

/// Why a sensor request failed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SensorError {
    /// The bus it's on said this.
    Bus(I2cError),
    /// The part has no such channel or attribute.
    NotSupported,
    /// Nothing's been fetched, so there's nothing to say.
    NoData,
    /// A value it can't take.
    InvalidValue,
    /// The part didn't answer in time, or what it said can't be right.
    Device,
    /// It's identified itself as something else.
    WrongPart,
    /// What it measured is beyond what it can measure.
    Overflow,
    /// The SPI controller it's on said this.
    Spi(SpiError),
    /// The buffer given is too small for what has to go in it.
    NoSpace,
}

impl From<SpiError> for SensorError {
    fn from(error: SpiError) -> Self {
        SensorError::Spi(error)
    }
}

impl From<I2cError> for SensorError {
    fn from(error: I2cError) -> Self {
        SensorError::Bus(error)
    }
}

/// What's measured, as Zephyr's `sensor_channel`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Channel {
    /// Degrees Celsius.
    AmbientTemp,
    /// Degrees Celsius, of the part itself.
    DieTemp,
    /// Degrees Celsius, of this remote diode of the part's.
    RemoteTemp(u8),
    /// Kilopascals.
    Pressure,
    /// Percent relative humidity.
    Humidity,
    /// Metres per second squared.
    AccelX,
    AccelY,
    AccelZ,
    /// Gauss.
    MagnX,
    MagnY,
    MagnZ,
    /// Volts.
    Voltage,
    /// Volts across the part's shunt.
    ShuntVoltage,
    /// Amperes.
    Current,
    /// Watts.
    Power,
    /// Radians per second.
    GyroX,
    GyroY,
    GyroZ,
    /// All three axes at once, for `read::Decoder`, which gives them together.
    AccelXyz,
    GyroXyz,
}

/// What can be set about how a part measures.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Attribute {
    /// In its channel's unit, for whichever alarm it has.
    UpperThreshold,
    LowerThreshold,
    /// Bits of a conversion.
    Resolution,
    /// In its channel's unit, as the largest it can reach.
    FullScale,
    /// Samples a second, in hertz.
    SamplingFrequency,
    /// Samples its FIFO interrupts at, as a whole number, and none to stop batching. Zephyr has this in
    /// the devicetree, or as a batch's duration.
    FifoWatermark,
}

/// A measurement in millionths of its unit, which is every part's own range and precision and more.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Default)]
pub struct SensorValue(pub i64);

impl SensorValue {
    pub const fn micro(micro: i64) -> Self {
        Self(micro)
    }

    pub const fn milli(milli: i64) -> Self {
        Self(milli * 1000)
    }

    pub const fn whole(value: i64) -> Self {
        Self(value * 1_000_000)
    }

    pub const fn as_micro(self) -> i64 {
        self.0
    }

    pub const fn as_milli(self) -> i64 {
        self.0 / 1000
    }

    /// As `n / d` of its unit.
    pub const fn ratio(n: i64, d: i64) -> Self {
        Self(n * 1_000_000 / d)
    }
}

/// How a sensor's found. A device of this class has `&'static dyn Sensor` as its `api`.
pub trait Sensor: Sync {
    /// Takes a new sample of all its channels.
    fn fetch(&self) -> Result<(), SensorError>;
    /// What the last sample had on this channel.
    fn get(&self, channel: Channel) -> Result<SensorValue, SensorError>;
    fn set_attribute(&self, _channel: Channel, _attribute: Attribute, _value: SensorValue) -> Result<(), SensorError> {
        Err(SensorError::NotSupported)
    }
    fn get_attribute(&self, _channel: Channel, _attribute: Attribute) -> Result<SensorValue, SensorError> {
        Err(SensorError::NotSupported)
    }
    /// Has `sink` told whenever the part raises this trigger, or stops telling anyone with `None`, as
    /// Zephyr's `sensor_trigger_set`. It's told in a thread, never in the interrupt handler, so it can
    /// use the sensor.
    fn trigger_set(&self, _trigger: Trigger, _sink: Option<&'static dyn TriggerSink>) -> Result<(), SensorError> {
        Err(SensorError::NotSupported)
    }
    /// Reads what the part has, raw and timestamped, into `buffer`: everything in its FIFO if it's
    /// batching, or else its latest sample. Returns how much of `buffer` that took. `decoder` makes
    /// values of it, then or later, as Zephyr's `sensor_read` and its decoders.
    fn read(&self, _buffer: &mut [u8]) -> Result<usize, SensorError> {
        Err(SensorError::NotSupported)
    }
    /// What makes values of what `read` gives.
    fn decoder(&self) -> Option<&'static dyn Decoder> {
        None
    }
}

/// What's different from one part to another, under `Sensor`, which adds the sharing.
pub trait SensorPart {
    /// Checks that the part's what it should be, and gets it going. Not ready if it can't.
    fn init(&mut self, bus: &dyn I2cBus) -> Result<(), SensorError>;
    fn fetch(&mut self, bus: &dyn I2cBus) -> Result<(), SensorError>;
    fn get(&self, channel: Channel) -> Result<SensorValue, SensorError>;
    fn set_attribute(
        &mut self,
        _bus: &dyn I2cBus,
        _channel: Channel,
        _attribute: Attribute,
        _value: SensorValue,
    ) -> Result<(), SensorError> {
        Err(SensorError::NotSupported)
    }
    fn get_attribute(
        &mut self,
        _bus: &dyn I2cBus,
        _channel: Channel,
        _attribute: Attribute,
    ) -> Result<SensorValue, SensorError> {
        Err(SensorError::NotSupported)
    }
}

pub(crate) fn read_u8(bus: &dyn I2cBus, address: u8, register: u8) -> Result<u8, SensorError> {
    let mut value = [0];
    bus.write_read(address, &[register], &mut value)?;
    Ok(value[0])
}

/// Most of these are read one big-endian register at a time, and all write by pointer then bytes.
pub(crate) fn read_be16(bus: &dyn I2cBus, address: u8, register: u8) -> Result<u16, SensorError> {
    let mut value = [0; 2];
    bus.write_read(address, &[register], &mut value)?;
    Ok(u16::from_be_bytes(value))
}

pub(crate) fn write_be16(bus: &dyn I2cBus, address: u8, register: u8, value: u16) -> Result<(), SensorError> {
    let [high, low] = value.to_be_bytes();
    bus.write(address, &[register, high, low])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_keep_their_units() {
        assert_eq!(SensorValue::milli(1500).as_micro(), 1_500_000);
        assert_eq!(SensorValue::whole(-2).as_milli(), -2000);
        assert_eq!(SensorValue::ratio(1, 16).as_micro(), 62_500);
        assert_eq!(SensorValue::ratio(-1, 16).as_micro(), -62_500);
    }
}
