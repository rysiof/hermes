//! Messages longer than a CAN frame, after Zephyr's `subsys/canbus/isotp`, by ISO 15765-2. The rules are in
//! `kcore::can::isotp`, and this is a controller and calls that wait. Each end is a `Channel`, which needs a
//! static of its own, as a controller's filter gets a plain function and a word.

use crate::can::{CanError, Filter, FilterId, Frame, Id};
use crate::sync::{MsgQueue, WaitError};
use crate::time::{Timeout, millis_to_ticks};
use hermes_drivers::can::CanRef;
pub use hermes_kcore::can::isotp::{IsoTpError, MAX_MESSAGE};
use hermes_kcore::can::isotp::{ReceiveStep, Receiver, SendStep, Sender, separation_micros};

/// What can go wrong.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Error {
    IsoTp(IsoTpError),
    Can(CanError),
    /// The standard's timeouts ran out, or whoever called's did.
    TimedOut,
}

impl From<IsoTpError> for Error {
    fn from(error: IsoTpError) -> Self {
        Self::IsoTp(error)
    }
}

impl From<CanError> for Error {
    fn from(error: CanError) -> Self {
        Self::Can(error)
    }
}

/// How long an answer can take, as the standard's N_Bs and N_Cr have it.
const ANSWER_TIMEOUT_MS: u64 = 1000;

#[derive(Clone, Copy)]
struct Bytes {
    length: u8,
    data: [u8; 8],
}

/// One end of a conversation: sends with one identifier and listens for another. Don't use it from two
/// threads at once.
pub struct Channel {
    frames: MsgQueue<Bytes, 32>,
}

fn on_frame(frame: &Frame, channel: usize) {
    // SAFETY: `open` put a `&'static Channel` there.
    let channel = unsafe { &*(channel as *const Channel) };
    let mut data = [0; 8];
    let bytes = frame.bytes();
    data[..bytes.len()].copy_from_slice(bytes);
    // If it's full, the frame's lost, which the numbers on the next one will show.
    let _ = channel.frames.put(
        Bytes {
            length: bytes.len() as u8,
            data,
        },
        Timeout::NoWait,
    );
}

/// A channel that's listening on a controller.
pub struct Open {
    channel: &'static Channel,
    can: CanRef,
    send_id: Id,
    filter: FilterId,
}

impl Channel {
    pub const fn new() -> Self {
        Self {
            frames: MsgQueue::new(),
        }
    }

    /// Starts listening, on a controller that's going or about to be.
    pub fn open(&'static self, can: CanRef, send_id: Id, receive_id: Id) -> Result<Open, Error> {
        let filter = can.add_rx_filter(Filter::exact(receive_id), on_frame, core::ptr::from_ref(self) as usize)?;
        Ok(Open {
            channel: self,
            can,
            send_id,
            filter,
        })
    }
}

impl Default for Channel {
    fn default() -> Self {
        Self::new()
    }
}

impl Open {
    fn send_frame(&self, bytes: &[u8]) -> Result<(), Error> {
        Ok(self.can.send(&Frame::data(self.send_id, bytes)?)?)
    }

    fn next_frame(&self, timeout: Timeout) -> Result<Bytes, Error> {
        self.channel.frames.get(timeout).map_err(|error| match error {
            WaitError::WouldBlock | WaitError::TimedOut => Error::TimedOut,
        })
    }

    /// Sends a message, and returns when it's all gone.
    pub fn send(&self, message: &[u8]) -> Result<(), Error> {
        let mut sender = Sender::new(message.len())?;
        let answer = Timeout::Ticks(millis_to_ticks(ANSWER_TIMEOUT_MS));
        let mut out = [0; 8];
        loop {
            match sender.next_frame(message, &mut out) {
                SendStep::Frame(length) => {
                    self.send_frame(&out[..length])?;
                    let wait = separation_micros(sender.separation());
                    if wait > 0 {
                        crate::thread::sleep_ticks(millis_to_ticks(u64::from(wait).div_ceil(1000)).max(1));
                    }
                }
                SendStep::WaitForFlow => {
                    let frame = self.next_frame(answer)?;
                    sender.on_frame(&frame.data[..usize::from(frame.length)])?;
                }
                SendStep::Finished => return Ok(()),
            }
        }
    }

    /// Waits for a message, and returns its length. `separation` and `block_size` are what's asked of the
    /// sender, as the standard has them.
    pub fn receive(
        &self,
        message: &mut [u8],
        block_size: u8,
        separation: u8,
        timeout: Timeout,
    ) -> Result<usize, Error> {
        let mut receiver = Receiver::new(block_size, separation);
        let mut wait = timeout;
        let answer = Timeout::Ticks(millis_to_ticks(ANSWER_TIMEOUT_MS));
        let mut out = [0; 8];
        loop {
            let frame = self.next_frame(wait)?;
            wait = answer;
            match receiver.on_frame(&frame.data[..usize::from(frame.length)], message, &mut out)? {
                ReceiveStep::Nothing => {}
                ReceiveStep::Flow(length) => self.send_frame(&out[..length])?,
                ReceiveStep::Finished(length) => return Ok(length),
            }
        }
    }
}

impl Drop for Open {
    fn drop(&mut self) {
        let _ = self.can.remove_rx_filter(self.filter);
    }
}
