//! Messages longer than a CAN frame, after Zephyr's `subsys/canbus/isotp`, by ISO 15765-2. The rules are in
//! `kcore::can::isotp`, and this is a controller and calls that wait. Each end is a `Channel`, which needs a
//! static of its own, as a controller's filter gets a plain function and a word.
//!
//! `Channel::open` is classic CAN as the 2004 edition has it. `Channel::open_with` takes `Options`, for the
//! 2016 edition: CAN FD frames of up to 64 bytes, with `CONFIG_CAN_FD_MODE`, and messages past 4095 bytes.

use crate::can::{CanError, Filter, FilterId, Frame, Id};
use crate::sync::{MsgQueue, WaitError};
use crate::time::{Timeout, millis_to_ticks};
use hermes_drivers::can::CanRef;
pub use hermes_kcore::can::isotp::{IsoTpError, MAX_MESSAGE, MAX_MESSAGE_ESCAPED};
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

/// The most a frame holds, which is what a channel's queue keeps of each.
const FRAME_BYTES: usize = if cfg!(CONFIG_CAN_FD_MODE) { 64 } else { 8 };

#[derive(Clone, Copy)]
struct Bytes {
    length: u8,
    data: [u8; FRAME_BYTES],
}

/// How a channel's frames go, as the 2016 edition has it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Options {
    /// How long its frames are, TX_DL: 8 for classic CAN, or a CAN FD length past that, which needs the
    /// controller in FD mode.
    pub frame_len: usize,
    /// Whether CAN FD frames have their data at the data phase's rate.
    pub brs: bool,
}

impl Options {
    /// Classic CAN, with messages past 4095 bytes.
    pub const CLASSIC: Self = Self {
        frame_len: 8,
        brs: false,
    };

    /// CAN FD frames of 64 bytes, at the data phase's rate.
    pub const FD: Self = Self {
        frame_len: 64,
        brs: true,
    };
}

/// One end of a conversation: sends with one identifier and listens for another. Don't use it from two
/// threads at once.
pub struct Channel {
    frames: MsgQueue<Bytes, 32>,
}

fn on_frame(frame: &Frame, channel: usize) {
    // SAFETY: `open` put a `&'static Channel` there.
    let channel = unsafe { &*(channel as *const Channel) };
    let mut data = [0; FRAME_BYTES];
    let bytes = frame.bytes();
    let Some(room) = data.get_mut(..bytes.len()) else {
        return;
    };
    room.copy_from_slice(bytes);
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
    /// `None` for the 2004 edition.
    options: Option<Options>,
}

impl Channel {
    pub const fn new() -> Self {
        Self {
            frames: MsgQueue::new(),
        }
    }

    /// Starts listening, on a controller that's going or about to be.
    pub fn open(&'static self, can: CanRef, send_id: Id, receive_id: Id) -> Result<Open, Error> {
        self.open_inner(can, send_id, receive_id, None)
    }

    /// As `open`, with frames as `options` says, and messages up to `MAX_MESSAGE_ESCAPED`. A frame length
    /// past what this build's frames hold is `BadLength`.
    pub fn open_with(&'static self, can: CanRef, send_id: Id, receive_id: Id, options: Options) -> Result<Open, Error> {
        if options.frame_len > FRAME_BYTES {
            return Err(Error::IsoTp(IsoTpError::BadLength));
        }
        self.open_inner(can, send_id, receive_id, Some(options))
    }

    fn open_inner(
        &'static self,
        can: CanRef,
        send_id: Id,
        receive_id: Id,
        options: Option<Options>,
    ) -> Result<Open, Error> {
        // What was left from an earlier conversation isn't part of this one.
        while self.frames.get(Timeout::NoWait).is_ok() {}
        let filter = can.add_rx_filter(Filter::exact(receive_id), on_frame, core::ptr::from_ref(self) as usize)?;
        Ok(Open {
            channel: self,
            can,
            send_id,
            filter,
            options,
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
        let frame = match self.options {
            Some(options) if options.frame_len > 8 => {
                let frame = Frame::fd(self.send_id, bytes)?;
                if options.brs { frame.with_brs()? } else { frame }
            }
            _ => Frame::data(self.send_id, bytes)?,
        };
        Ok(self.can.send(&frame)?)
    }

    fn next_frame(&self, timeout: Timeout) -> Result<Bytes, Error> {
        self.channel.frames.get(timeout).map_err(|error| match error {
            WaitError::WouldBlock | WaitError::TimedOut => Error::TimedOut,
        })
    }

    /// Sends a message, and returns when it's all gone.
    pub fn send(&self, message: &[u8]) -> Result<(), Error> {
        let mut sender = match self.options {
            None => Sender::new(message.len())?,
            Some(options) => Sender::with_frame_len(message.len(), options.frame_len)?,
        };
        let answer = Timeout::Ticks(millis_to_ticks(ANSWER_TIMEOUT_MS));
        let mut out = [0; FRAME_BYTES];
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
