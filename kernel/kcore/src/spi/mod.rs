//! SPI with no hardware in sight: what a controller promises, and the protocols spoken over one. The
//! drivers in `hermes_drivers::spi` only open registers.
//!
//! `storage::spi_nor::SpiBus` is one peripheral's view of this: a transaction, with its chip already
//! chosen. `SpiDevice` is what makes one from a controller, a chip select and a configuration, as a
//! Zephyr `spi_dt_spec` is.

pub mod pl022;
pub mod sifive;
pub mod sim;

use crate::gpio::GpioPort;
use crate::storage::StorageError;
use crate::storage::spi_nor::SpiBus;

/// Why a transaction failed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SpiError {
    /// Another thread has the bus, and this caller can't wait for it, being a handler or the like.
    Busy,
    /// The controller's suspended.
    Suspended,
    /// The controller stopped making progress.
    Timeout,
    /// It can't run at or below that frequency, or in that mode.
    Unsupported,
    /// The chip select couldn't be moved.
    ChipSelect,
}

impl From<SpiError> for StorageError {
    fn from(error: SpiError) -> Self {
        match error {
            SpiError::Timeout => StorageError::Timeout,
            SpiError::Unsupported => StorageError::Unsupported,
            SpiError::Busy | SpiError::Suspended | SpiError::ChipSelect => StorageError::Device,
        }
    }
}

/// How the clock idles and which edge samples, as modes 0 to 3 number them.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SpiMode {
    Mode0,
    Mode1,
    Mode2,
    Mode3,
}

impl SpiMode {
    /// Clock polarity, and clock phase.
    pub const fn bits(self) -> (bool, bool) {
        match self {
            SpiMode::Mode0 => (false, false),
            SpiMode::Mode1 => (false, true),
            SpiMode::Mode2 => (true, false),
            SpiMode::Mode3 => (true, true),
        }
    }
}

/// How a transaction is to run. Words are eight bits, most significant bit first.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct SpiConfig {
    /// The clock runs at or below this. Zero is refused.
    pub frequency: u32,
    pub mode: SpiMode,
    /// Feed what goes out back in, if the controller has a way to, as Zephyr's `SPI_MODE_LOOP`.
    pub loopback: bool,
}

impl SpiConfig {
    pub const fn new(frequency: u32) -> Self {
        Self {
            frequency,
            mode: SpiMode::Mode0,
            loopback: false,
        }
    }

    pub const fn mode(mut self, mode: SpiMode) -> Self {
        self.mode = mode;
        self
    }

    pub const fn loopback(mut self) -> Self {
        self.loopback = true;
        self
    }
}

/// Chooses the peripheral at the far end. Not all controllers have a line of their own for this, and
/// where there are several chips, they can't.
pub trait ChipSelect {
    fn set_active(&self, active: bool) -> Result<(), SpiError>;
}

/// A chip select on a pin, which is usually what it is. The pin's configuration says if it's active low.
pub struct GpioChipSelect<'a> {
    pub port: &'a (dyn GpioPort + Sync),
    pub pin: u8,
}

impl ChipSelect for GpioChipSelect<'_> {
    fn set_active(&self, active: bool) -> Result<(), SpiError> {
        self.port.set(self.pin, active).map_err(|_| SpiError::ChipSelect)
    }
}

/// An SPI controller, as in Zephyr's `spi_driver_api`. It can be shared between threads, and
/// transactions wait for each other, unless the caller can't wait.
pub trait SpiController {
    /// One half-duplex transaction: `command`, then `out`, then reading into `input`, with the chip
    /// selected throughout. With no chip select, nothing is moved for it.
    fn transfer(
        &self,
        config: &SpiConfig,
        cs: Option<&dyn ChipSelect>,
        command: &[u8],
        out: &[u8],
        input: &mut [u8],
    ) -> Result<(), SpiError>;

    /// One full-duplex transaction, of as many bytes as the longer of the two. What's missing from
    /// `tx` goes out as zeros, and what `rx` has no room for is dropped.
    fn transceive(
        &self,
        config: &SpiConfig,
        cs: Option<&dyn ChipSelect>,
        tx: &[u8],
        rx: &mut [u8],
    ) -> Result<(), SpiError>;

    /// Holds the controller's own chip select `line` active, or lets it go, for a peripheral that has to stay
    /// selected across several transactions, as an SD card in SPI mode does. A controller with no lines of
    /// its own can't.
    fn hold_cs(&self, line: u8, active: bool) -> Result<(), SpiError> {
        let _ = (line, active);
        Err(SpiError::ChipSelect)
    }
}

/// One of a controller's own chip selects, as a [`ChipSelect`].
pub struct ControllerCs<'a> {
    pub controller: &'a (dyn SpiController + Sync),
    pub line: u8,
}

impl ChipSelect for ControllerCs<'_> {
    fn set_active(&self, active: bool) -> Result<(), SpiError> {
        self.controller.hold_cs(self.line, active)
    }
}

/// One peripheral on a controller, which is what speaks `SpiBus`.
#[derive(Clone, Copy)]
pub struct SpiDevice<'a> {
    pub controller: &'a (dyn SpiController + Sync),
    pub config: SpiConfig,
    pub cs: Option<&'a (dyn ChipSelect + Sync)>,
}

impl SpiBus for SpiDevice<'_> {
    fn transfer(&mut self, command: &[u8], out: &[u8], input: &mut [u8]) -> Result<(), StorageError> {
        let cs = self.cs.map(|cs| cs as &dyn ChipSelect);
        self.controller
            .transfer(&self.config, cs, command, out, input)
            .map_err(StorageError::from)
    }
}
