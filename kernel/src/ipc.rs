//! Named services and the messages between them. Filled in with the loader.
use hermes_abi::{Error, IpcCall, IpcReceived};

pub(crate) fn register_from_user(_name: usize, _len: usize) -> Result<usize, Error> {
    Err(Error::NoSuchCall)
}

pub(crate) fn lookup_from_user(_name: usize, _len: usize) -> Result<usize, Error> {
    Err(Error::NoSuchCall)
}

pub(crate) fn call_from_user(_handle: usize, _message: IpcCall) -> Result<usize, Error> {
    Err(Error::NoSuchCall)
}

pub(crate) fn receive_from_user(_handle: usize, _buffer: usize, _capacity: usize) -> Result<IpcReceived, Error> {
    Err(Error::NoSuchCall)
}

pub(crate) fn reply_from_user(_token: usize, _reply: usize, _len: usize) -> Result<(), Error> {
    Err(Error::NoSuchCall)
}
