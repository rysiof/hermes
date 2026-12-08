//! I2C with no hardware in sight: what a bus promises, and the protocols spoken over it. The drivers
//! in `hermes_drivers::i2c` only open registers.

pub mod bitbang;
pub mod bsc;
pub mod sim;
pub mod smbus;
pub mod tca954x;

/// Why a transfer failed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum I2cError {
    /// Nothing acknowledged its address, or an SMBus controller couldn't say which byte it was.
    AddressNack,
    /// The target stopped acknowledging part way through.
    DataNack,
    /// Another thread has the bus, and this caller can't wait for it, being a handler or the like.
    Busy,
    /// Another controller on the bus won the line.
    ArbitrationLost,
    /// A line stayed low, even after trying to clear it.
    BusStuck,
    /// A target held the clock low for too long, or the controller never finished.
    Timeout,
    /// The controller reported a failure of its own.
    Device,
    /// The addresses or messages don't make a transfer anyone can perform.
    InvalidMessage,
    /// A transfer this controller can't do. SMBus can't do most shapes of them.
    Unsupported,
}

/// One message in a transfer.
#[derive(Debug, PartialEq, Eq)]
pub enum I2cMsg<'a> {
    Write(&'a [u8]),
    Read(&'a mut [u8]),
}

/// An I2C controller, as in Zephyr's `i2c_driver_api`.
///
/// Messages in one transfer are joined by a repeated START where the direction changes, and go out
/// as one stream where it doesn't, so that an address and data can sit in separate buffers. A STOP
/// ends the transfer, even if it failed. Addresses are 7 bits.
///
/// It can be shared between threads, and transfers wait for each other. A handler can't wait, so it
/// gets `Busy` instead.
pub trait I2cBus {
    fn transfer(&self, address: u8, messages: &mut [I2cMsg]) -> Result<(), I2cError>;

    fn write(&self, address: u8, data: &[u8]) -> Result<(), I2cError> {
        self.transfer(address, &mut [I2cMsg::Write(data)])
    }

    fn read(&self, address: u8, buffer: &mut [u8]) -> Result<(), I2cError> {
        self.transfer(address, &mut [I2cMsg::Read(buffer)])
    }

    fn write_read(&self, address: u8, out: &[u8], input: &mut [u8]) -> Result<(), I2cError> {
        self.transfer(address, &mut [I2cMsg::Write(out), I2cMsg::Read(input)])
    }

    /// Whether anything acknowledges this address, which writes nothing to it.
    fn probe(&self, address: u8) -> Result<bool, I2cError> {
        match self.write(address, &[]) {
            Ok(()) => Ok(true),
            Err(I2cError::AddressNack) => Ok(false),
            Err(other) => Err(other),
        }
    }
}

impl<T: I2cBus + ?Sized> I2cBus for &T {
    fn transfer(&self, address: u8, messages: &mut [I2cMsg]) -> Result<(), I2cError> {
        (**self).transfer(address, messages)
    }
}

/// What every controller checks first: a 7-bit address, and something to do. A read of nothing can't
/// be done, as it takes a byte to tell the target to stop.
pub fn check_transfer(address: u8, messages: &[I2cMsg]) -> Result<(), I2cError> {
    let empty_read = messages.iter().any(|m| matches!(m, I2cMsg::Read(b) if b.is_empty()));
    if address > 0x7f || messages.is_empty() || empty_read {
        return Err(I2cError::InvalidMessage);
    }
    Ok(())
}
