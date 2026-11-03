//! Sensors, as Zephyr's: find one by its devicetree label, fetch, and ask for a channel.
//!
//! ```ignore
//! let sensor = hermes::sensor::get("temp0").unwrap();
//! sensor.fetch()?;
//! let degrees = sensor.get(Channel::AmbientTemp)?;
//! ```
//!
//! Or, for one that batches, have a thread sleep until its FIFO's ready, and read it all at once:
//!
//! ```ignore
//! static IMU: Stream = Stream::new();
//! IMU.start(imu, Trigger::new(TriggerKind::FifoWatermark, Channel::AccelXyz))?;
//! loop {
//!     let length = IMU.next(imu, &mut buffer, Timeout::Forever)?;
//!     read::for_each_frame(imu.decoder().unwrap(), &buffer[..length], Channel::GyroXyz, |frame| ...)?;
//! }
//! ```

use crate::sync::Semaphore;
use crate::time::Timeout;
use hermes_drivers::sensor::SensorRef;
pub use hermes_kcore::sensor::trigger::{Handler, TriggerSet};
pub use hermes_kcore::sensor::{
    Attribute, Channel, Decoder, Frame, Sensor, SensorError, SensorValue, Trigger, TriggerEvent, TriggerKind,
    TriggerSink, fusion, read,
};

/// The sensor with this devicetree label or path, if it's started.
pub fn get(name: &str) -> Option<SensorRef> {
    let device = crate::device::get(name)?;
    device.is_ready().then(|| device.api::<SensorRef>().copied())?
}

/// The time a sensor's samples are stamped with: the kernel's uptime, in nanoseconds, at the
/// resolution of its tick.
#[unsafe(no_mangle)]
fn hermes_sensor_now_ns() -> u64 {
    let ticks = crate::time::now();
    (u128::from(ticks) * 1_000_000_000 / u128::from(hermes_drivers::timer::TICK_HZ)) as u64
}

#[cfg(CONFIG_SENSOR_TRIGGER)]
mod deferred {
    use crate::workq::Work;

    /// One item for every sensor's interrupts, which the drivers keep a bit each for.
    static SENSORS: Work = Work::new(hermes_drivers::sensor::trigger::run_pending);

    #[unsafe(no_mangle)]
    fn hermes_sensor_defer() {
        SENSORS.submit();
    }
}

/// A thread's way to sleep until a sensor has something, and then read it: a sink that wakes
/// whoever's waiting in `next`. Declare it in a static.
pub struct Stream {
    ready: Semaphore,
}

impl Stream {
    pub const fn new() -> Self {
        Self {
            ready: Semaphore::new(0, 1),
        }
    }

    /// Has the sensor wake this for `trigger`.
    pub fn start(&'static self, sensor: SensorRef, trigger: Trigger) -> Result<(), SensorError> {
        sensor.trigger_set(trigger, Some(self))
    }

    pub fn stop(&'static self, sensor: SensorRef, trigger: Trigger) -> Result<(), SensorError> {
        sensor.trigger_set(trigger, None)
    }

    /// Waits for the trigger, then reads what the sensor has into `buffer`. `NoData` if it didn't come
    /// in time. Several triggers before a read are one read's worth, as a FIFO keeps what came.
    pub fn next(&'static self, sensor: SensorRef, buffer: &mut [u8], timeout: Timeout) -> Result<usize, SensorError> {
        self.ready.take(timeout).map_err(|_| SensorError::NoData)?;
        sensor.read(buffer)
    }

    /// Waits for the trigger and nothing else, for what reads in its own way.
    pub fn wait(&'static self, timeout: Timeout) -> Result<(), SensorError> {
        self.ready.take(timeout).map_err(|_| SensorError::NoData)
    }
}

impl Default for Stream {
    fn default() -> Self {
        Self::new()
    }
}

impl TriggerSink for Stream {
    fn triggered(&'static self, _sensor: &'static dyn Sensor, _event: TriggerEvent) {
        self.ready.give();
    }
}
