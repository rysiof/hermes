//! Messages longer than a CAN frame, by ISO 15765-2, after Zephyr's `subsys/canbus/isotp`: cut into frames
//! that the receiver paces with flow control. Normal addressing. These are machines, and `hermes::isotp` has
//! the controller and the clock.
//!
//! As the 2004 edition, `Sender::new` is classic CAN's: up to 4095 bytes, with no padding. As the 2016 edition,
//! `Sender::with_frame_len` sends frames of any CAN FD length, padded to one a data length code says,
//! and messages past 4095 bytes by the first frame's escape, with 32 bits of length. A `Receiver` takes
//! both, and learns how long the sender's frames are from its first one.

use super::{fd_len_at_least, len_to_dlc};

/// The most a message can be, in the 12 bits a first frame has to say so.
pub const MAX_MESSAGE: usize = 4095;
/// The most a message can be with the 2016 edition's escape, in 32 bits.
pub const MAX_MESSAGE_ESCAPED: u32 = u32::MAX;
const SINGLE_MAX: usize = 7;
/// What frames are filled out with, as the standard recommends.
pub const PADDING: u8 = 0xcc;

/// What's gone wrong, which ends the message.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum IsoTpError {
    /// Longer than can be said, or than there's room for, or nothing at all.
    BadLength,
    /// A frame that means nothing, with a kind or length that can't be.
    Malformed,
    /// A frame out of its order, so something was lost.
    WrongSequence,
    /// The receiver said no.
    Overflow,
    /// A frame that doesn't belong at this point, as nothing was expected.
    Unexpected,
}

/// What a flow control frame asks.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FlowStatus {
    /// Go on: `block_size` frames, then wait for another of these, or all of it with 0.
    Continue,
    Wait,
    Overflow,
}

/// What a frame is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Pci<'a> {
    Single(&'a [u8]),
    First {
        total: u32,
        data: &'a [u8],
    },
    Consecutive {
        index: u8,
        data: &'a [u8],
    },
    Flow {
        status: FlowStatus,
        block_size: u8,
        separation: u8,
    },
}

/// Whether a frame this long is one a sender's frames could all be: classic's 8, or a CAN FD length
/// past that.
const fn is_frame_len(len: usize) -> bool {
    len >= 8 && len_to_dlc(len).is_some()
}

/// Works out what a frame's bytes are.
pub fn parse(frame: &[u8]) -> Result<Pci<'_>, IsoTpError> {
    let (&first, rest) = frame.split_first().ok_or(IsoTpError::Malformed)?;
    let low = first & 0xf;
    match first >> 4 {
        // Up to 8 bytes of frame, the length is in the first byte. Past 8 it's in the second, after
        // a zero, which is the escape.
        0 if frame.len() <= 8 => {
            let length = usize::from(low);
            if length == 0 || length > SINGLE_MAX || length > rest.len() {
                return Err(IsoTpError::Malformed);
            }
            Ok(Pci::Single(&rest[..length]))
        }
        0 => {
            let (&length, data) = rest.split_first().ok_or(IsoTpError::Malformed)?;
            let length = usize::from(length);
            // What would fit in a frame of 8 bytes had to be sent as one.
            if low != 0 || length <= SINGLE_MAX || length > data.len() {
                return Err(IsoTpError::Malformed);
            }
            Ok(Pci::Single(&data[..length]))
        }
        1 => {
            if !is_frame_len(frame.len()) {
                return Err(IsoTpError::Malformed);
            }
            let (&high, data) = rest.split_first().ok_or(IsoTpError::Malformed)?;
            let short = u32::from(low) << 8 | u32::from(high);
            let (total, data) = if short == 0 {
                let [a, b, c, d, data @ ..] = data else {
                    return Err(IsoTpError::Malformed);
                };
                let total = u32::from_be_bytes([*a, *b, *c, *d]);
                // The escape is only for what 12 bits can't say.
                if total as usize <= MAX_MESSAGE {
                    return Err(IsoTpError::Malformed);
                }
                (total, data)
            } else {
                (short, data)
            };
            // Anything that would fit in a single frame of this size had to be one.
            let single_max = if frame.len() == 8 { SINGLE_MAX } else { frame.len() - 2 };
            if total as usize <= single_max {
                return Err(IsoTpError::Malformed);
            }
            Ok(Pci::First { total, data })
        }
        2 => {
            if rest.is_empty() {
                return Err(IsoTpError::Malformed);
            }
            Ok(Pci::Consecutive { index: low, data: rest })
        }
        3 => {
            let [block_size, separation, ..] = rest else {
                return Err(IsoTpError::Malformed);
            };
            let status = match low {
                0 => FlowStatus::Continue,
                1 => FlowStatus::Wait,
                2 => FlowStatus::Overflow,
                _ => return Err(IsoTpError::Malformed),
            };
            Ok(Pci::Flow {
                status,
                block_size: *block_size,
                separation: *separation,
            })
        }
        _ => Err(IsoTpError::Malformed),
    }
}

/// How long the separation time byte asks to wait between frames, in microseconds, as the standard
/// reads it. Reserved values mean as long as can be asked for.
pub const fn separation_micros(byte: u8) -> u32 {
    match byte {
        0..=0x7f => byte as u32 * 1000,
        0xf1..=0xf9 => (byte as u32 - 0xf0) * 100,
        _ => 127_000,
    }
}

/// What a sender does next.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SendStep {
    /// Send these bytes as a frame.
    Frame(usize),
    /// Wait for flow control.
    WaitForFlow,
    Finished,
}

/// Fills out a frame of `used` bytes to the next length a CAN FD frame can have, past 8. Up to 8,
/// any length is a frame's, and nothing's added, as classic CAN had it.
fn padded(out: &mut [u8], used: usize) -> usize {
    let length = fd_len_at_least(used).unwrap_or(used);
    out[used..length].fill(PADDING);
    length
}

/// Sending one message.
#[derive(Clone, Copy, Debug)]
pub struct Sender {
    total: usize,
    sent: usize,
    /// How long its frames are, TX_DL as the standard calls it.
    frame_len: usize,
    next_index: u8,
    /// Frames left before more flow control is needed, or `None` for no limit.
    credit: Option<u8>,
    waiting: bool,
    began: bool,
    /// What the receiver asked for, to wait between frames.
    separation: u8,
}

impl Sender {
    /// On classic CAN, as the 2004 edition has it.
    pub const fn new(total: usize) -> Result<Self, IsoTpError> {
        if total > MAX_MESSAGE {
            return Err(IsoTpError::BadLength);
        }
        Self::with_frame_len(total, 8)
    }

    /// As the 2016 edition: frames of `frame_len` bytes, 8 for classic CAN or a CAN FD length past it,
    /// and up to 4 GiB.
    pub const fn with_frame_len(total: usize, frame_len: usize) -> Result<Self, IsoTpError> {
        if total == 0 || total as u64 > MAX_MESSAGE_ESCAPED as u64 || !is_frame_len(frame_len) {
            return Err(IsoTpError::BadLength);
        }
        Ok(Self {
            total,
            sent: 0,
            frame_len,
            next_index: 1,
            credit: Some(0),
            waiting: false,
            began: false,
            separation: 0,
        })
    }

    pub const fn separation(&self) -> u8 {
        self.separation
    }

    pub const fn frame_len(&self) -> usize {
        self.frame_len
    }

    /// The next frame's bytes, if one can go now. `message` has to be the same each time, and `out`
    /// at least as long as a frame.
    pub fn next_frame(&mut self, message: &[u8], out: &mut [u8]) -> SendStep {
        if !self.began {
            self.began = true;
            return SendStep::Frame(self.first_frame(message, out));
        }
        if self.sent == self.total {
            return SendStep::Finished;
        }
        if self.waiting {
            return SendStep::WaitForFlow;
        }
        let length = (self.total - self.sent).min(self.frame_len - 1);
        out[0] = 0x20 | self.next_index;
        out[1..=length].copy_from_slice(&message[self.sent..self.sent + length]);
        self.sent += length;
        self.next_index = (self.next_index + 1) & 0xf;
        if let Some(credit) = &mut self.credit {
            *credit -= 1;
            if *credit == 0 {
                self.waiting = true;
            }
        }
        SendStep::Frame(padded(out, 1 + length))
    }

    fn first_frame(&mut self, message: &[u8], out: &mut [u8]) -> usize {
        let total = self.total;
        if total <= SINGLE_MAX {
            out[0] = total as u8;
            out[1..=total].copy_from_slice(&message[..total]);
            self.sent = total;
            return 1 + total;
        }
        if total <= self.frame_len - 2 {
            out[0] = 0;
            out[1] = total as u8;
            out[2..2 + total].copy_from_slice(&message[..total]);
            self.sent = total;
            return padded(out, 2 + total);
        }
        let header = if total <= MAX_MESSAGE {
            out[0] = 0x10 | (total >> 8) as u8;
            out[1] = total as u8;
            2
        } else {
            out[0] = 0x10;
            out[1] = 0;
            out[2..6].copy_from_slice(&(total as u32).to_be_bytes());
            6
        };
        let data = self.frame_len - header;
        out[header..self.frame_len].copy_from_slice(&message[..data]);
        self.sent = data;
        self.waiting = true;
        self.frame_len
    }

    /// Takes a frame from the receiver.
    pub fn on_frame(&mut self, frame: &[u8]) -> Result<(), IsoTpError> {
        let Pci::Flow {
            status,
            block_size,
            separation,
        } = parse(frame)?
        else {
            return Err(IsoTpError::Unexpected);
        };
        if !self.waiting {
            return Err(IsoTpError::Unexpected);
        }
        match status {
            FlowStatus::Continue => {
                self.waiting = false;
                self.credit = if block_size == 0 { None } else { Some(block_size) };
                self.separation = separation;
                Ok(())
            }
            FlowStatus::Wait => Ok(()),
            FlowStatus::Overflow => Err(IsoTpError::Overflow),
        }
    }
}

/// What a receiver does next.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ReceiveStep {
    /// Nothing but wait.
    Nothing,
    /// Send this flow control frame.
    Flow(usize),
    /// It's all here, this long.
    Finished(usize),
}

/// Receiving one message, into a buffer.
#[derive(Clone, Copy, Debug)]
pub struct Receiver {
    total: usize,
    received: usize,
    /// How long the sender's frames are, from its first: RX_DL.
    frame_len: usize,
    next_index: u8,
    /// How many frames to ask for at once, with 0 for all of them.
    block_size: u8,
    separation: u8,
    /// Frames still to come of those last asked for.
    credit: u8,
    began: bool,
}

impl Receiver {
    pub const fn new(block_size: u8, separation: u8) -> Self {
        Self {
            total: 0,
            received: 0,
            frame_len: 8,
            next_index: 1,
            block_size,
            separation,
            credit: 0,
            began: false,
        }
    }

    fn write_flow(&self, status: u8, out: &mut [u8]) -> usize {
        out[0] = 0x30 | status;
        out[1] = self.block_size;
        out[2] = self.separation;
        3
    }

    /// Takes a frame from the sender, and puts what's in it in `message`. `out` is for a flow
    /// control frame, of 3 bytes.
    pub fn on_frame(&mut self, frame: &[u8], message: &mut [u8], out: &mut [u8]) -> Result<ReceiveStep, IsoTpError> {
        match parse(frame)? {
            Pci::Single(data) => {
                if self.began {
                    return Err(IsoTpError::Unexpected);
                }
                message
                    .get_mut(..data.len())
                    .ok_or(IsoTpError::BadLength)?
                    .copy_from_slice(data);
                Ok(ReceiveStep::Finished(data.len()))
            }
            Pci::First { total, data } => {
                if self.began {
                    return Err(IsoTpError::Unexpected);
                }
                let total = total as usize;
                if total > message.len() {
                    // It's told it can't, rather than waiting for it to time out.
                    return Ok(ReceiveStep::Flow(self.write_flow(2, out)));
                }
                self.began = true;
                self.total = total;
                self.frame_len = frame.len();
                message[..data.len()].copy_from_slice(data);
                self.received = data.len();
                self.next_index = 1;
                self.credit = self.block_size;
                Ok(ReceiveStep::Flow(self.write_flow(0, out)))
            }
            Pci::Consecutive { index, data } => {
                if !self.began {
                    return Err(IsoTpError::Unexpected);
                }
                if index != self.next_index {
                    return Err(IsoTpError::WrongSequence);
                }
                let length = (self.frame_len - 1).min(self.total - self.received);
                // Every frame but the last is as long as the first, and the last holds what's left.
                if frame.len() > self.frame_len || data.len() < length {
                    return Err(IsoTpError::Malformed);
                }
                self.next_index = (self.next_index + 1) & 0xf;
                message[self.received..self.received + length].copy_from_slice(&data[..length]);
                self.received += length;
                if self.received == self.total {
                    self.began = false;
                    return Ok(ReceiveStep::Finished(self.total));
                }
                if self.block_size != 0 {
                    self.credit -= 1;
                    if self.credit == 0 {
                        self.credit = self.block_size;
                        return Ok(ReceiveStep::Flow(self.write_flow(0, out)));
                    }
                }
                Ok(ReceiveStep::Nothing)
            }
            Pci::Flow { .. } => Err(IsoTpError::Unexpected),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Rng;
    use std::{vec, vec::Vec};

    #[test]
    fn frames_as_the_standard_has_them() {
        let message: Vec<u8> = (1..=20).collect();
        let mut out = [0; 8];
        // A single frame.
        let mut sender = Sender::new(3).unwrap();
        assert_eq!(sender.next_frame(&message, &mut out), SendStep::Frame(4));
        assert_eq!(&out[..4], &[0x03, 1, 2, 3]);
        assert_eq!(sender.next_frame(&message, &mut out), SendStep::Finished);
        // A first frame, that says 20, then waits.
        let mut sender = Sender::new(20).unwrap();
        assert_eq!(sender.next_frame(&message, &mut out), SendStep::Frame(8));
        assert_eq!(out, [0x10, 20, 1, 2, 3, 4, 5, 6]);
        assert_eq!(sender.next_frame(&message, &mut out), SendStep::WaitForFlow);
        sender.on_frame(&[0x30, 0, 5]).unwrap();
        assert_eq!(sender.separation(), 5);
        assert_eq!(sender.next_frame(&message, &mut out), SendStep::Frame(8));
        assert_eq!(out, [0x21, 7, 8, 9, 10, 11, 12, 13]);
        assert_eq!(sender.next_frame(&message, &mut out), SendStep::Frame(8));
        assert_eq!(out, [0x22, 14, 15, 16, 17, 18, 19, 20]);
        assert_eq!(sender.next_frame(&message, &mut out), SendStep::Finished);
    }

    #[test]
    fn lengths_at_the_edges() {
        assert_eq!(Sender::new(0).map(|_| ()), Err(IsoTpError::BadLength));
        assert_eq!(Sender::new(4096).map(|_| ()), Err(IsoTpError::BadLength));
        let message = vec![9; 4095];
        let mut out = [0; 8];
        let mut sender = Sender::new(4095).unwrap();
        sender.next_frame(&message, &mut out);
        assert_eq!(&out[..2], &[0x1f, 0xff]);
        let mut sender = Sender::new(7).unwrap();
        assert_eq!(sender.next_frame(&message, &mut out), SendStep::Frame(8));
        assert_eq!(out[0], 7);
        let mut sender = Sender::new(8).unwrap();
        sender.next_frame(&message, &mut out);
        assert_eq!(&out[..2], &[0x10, 8]);
    }

    #[test]
    fn what_doesnt_parse() {
        for bad in [
            &[][..],
            &[0x00],
            &[0x08, 1, 2, 3, 4, 5, 6, 7],
            &[0x03, 1],
            &[0x10],
            &[0x10, 7, 1, 2, 3, 4, 5, 6],
            &[0x10, 8, 1],
            &[0x20],
            &[0x30, 0],
            &[0x33, 0, 0],
            &[0x40, 0, 0],
        ] {
            assert_eq!(parse(bad), Err(IsoTpError::Malformed), "{bad:02x?}");
        }
    }

    #[test]
    fn separation_times() {
        assert_eq!(separation_micros(0), 0);
        assert_eq!(separation_micros(0x7f), 127_000);
        assert_eq!(separation_micros(0xf1), 100);
        assert_eq!(separation_micros(0xf9), 900);
        assert_eq!(separation_micros(0x80), 127_000);
        assert_eq!(separation_micros(0xfa), 127_000);
    }

    #[test]
    fn a_block_size_is_kept_to_by_both_ends() {
        let message: Vec<u8> = (0..=255).collect();
        let mut sender = Sender::new(256).unwrap();
        let mut receiver = Receiver::new(3, 0);
        let mut got = vec![0; 256];
        let (mut out, mut flow) = ([0; 8], [0; 8]);
        let mut flows = 0;
        let mut since_flow = 0;
        loop {
            match sender.next_frame(&message, &mut out) {
                SendStep::Frame(length) => {
                    since_flow += 1;
                    match receiver.on_frame(&out[..length], &mut got, &mut flow).unwrap() {
                        ReceiveStep::Flow(flow_length) => {
                            flows += 1;
                            // One first frame, or exactly three of the others.
                            assert_eq!(since_flow, if flows == 1 { 1 } else { 3 });
                            since_flow = 0;
                            sender.on_frame(&flow[..flow_length]).unwrap();
                        }
                        ReceiveStep::Finished(total) => {
                            assert_eq!(total, 256);
                            break;
                        }
                        ReceiveStep::Nothing => {}
                    }
                }
                other => panic!("{other:?}"),
            }
        }
        assert_eq!(got, message);
        assert!(flows > 10);
    }

    #[test]
    fn a_receiver_with_too_little_room_says_so_and_a_sender_stops() {
        let message = vec![1; 100];
        let mut sender = Sender::new(100).unwrap();
        let mut receiver = Receiver::new(0, 0);
        let mut got = [0; 50];
        let (mut out, mut flow) = ([0; 8], [0; 8]);
        let SendStep::Frame(length) = sender.next_frame(&message, &mut out) else {
            panic!()
        };
        let ReceiveStep::Flow(flow_length) = receiver.on_frame(&out[..length], &mut got, &mut flow).unwrap() else {
            panic!()
        };
        assert_eq!(sender.on_frame(&flow[..flow_length]), Err(IsoTpError::Overflow));
    }

    #[test]
    fn wait_means_wait() {
        let message = vec![1; 100];
        let mut out = [0; 8];
        let mut sender = Sender::new(100).unwrap();
        sender.next_frame(&message, &mut out);
        sender.on_frame(&[0x31, 0, 0]).unwrap();
        assert_eq!(sender.next_frame(&message, &mut out), SendStep::WaitForFlow);
        sender.on_frame(&[0x30, 0, 0]).unwrap();
        assert!(matches!(sender.next_frame(&message, &mut out), SendStep::Frame(_)));
    }

    #[test]
    fn frames_that_dont_belong() {
        let mut got = [0; 64];
        let mut flow = [0; 8];
        let mut receiver = Receiver::new(0, 0);
        // A consecutive frame with nothing begun.
        assert_eq!(
            receiver.on_frame(&[0x21, 1], &mut got, &mut flow),
            Err(IsoTpError::Unexpected)
        );
        assert_eq!(
            receiver.on_frame(&[0x30, 0, 0], &mut got, &mut flow),
            Err(IsoTpError::Unexpected)
        );
        receiver
            .on_frame(&[0x10, 20, 1, 2, 3, 4, 5, 6], &mut got, &mut flow)
            .unwrap();
        // A lost frame shows in the next one's number.
        assert_eq!(
            receiver.on_frame(&[0x22, 1, 2], &mut got, &mut flow),
            Err(IsoTpError::WrongSequence)
        );
        // And the beginning of another, in the middle of this.
        assert_eq!(
            receiver.on_frame(&[0x10, 20, 1, 2, 3, 4, 5, 6], &mut got, &mut flow),
            Err(IsoTpError::Unexpected)
        );
        assert_eq!(
            receiver.on_frame(&[0x01, 1], &mut got, &mut flow),
            Err(IsoTpError::Unexpected)
        );
        // A sender with flow control it wasn't waiting for.
        let mut sender = Sender::new(3).unwrap();
        assert_eq!(sender.on_frame(&[0x30, 0, 0]), Err(IsoTpError::Unexpected));
        assert_eq!(sender.on_frame(&[0x01, 1]), Err(IsoTpError::Unexpected));
    }

    #[test]
    fn any_length_and_block_size_through_and_past_sixteen_frames() {
        let mut rng = Rng::new(51);
        for _ in 0..3000 {
            let total = 1 + rng.below(MAX_MESSAGE as u64) as usize;
            let block_size = rng.below(20) as u8;
            let message: Vec<u8> = (0..total).map(|_| rng.next() as u8).collect();
            let mut sender = Sender::new(total).unwrap();
            let mut receiver = Receiver::new(block_size, 0);
            let mut got = vec![0; total];
            let (mut out, mut flow) = ([0; 8], [0; 8]);
            loop {
                let SendStep::Frame(length) = sender.next_frame(&message, &mut out) else {
                    panic!("sender stopped with the receiver still waiting");
                };
                match receiver.on_frame(&out[..length], &mut got, &mut flow).unwrap() {
                    ReceiveStep::Finished(length) => {
                        assert_eq!(length, total);
                        break;
                    }
                    ReceiveStep::Flow(length) => sender.on_frame(&flow[..length]).unwrap(),
                    ReceiveStep::Nothing => {}
                }
            }
            assert_eq!(got, message);
            assert_eq!(sender.next_frame(&message, &mut out), SendStep::Finished);
        }
    }

    #[test]
    fn anything_at_all_is_survived() {
        let mut rng = Rng::new(52);
        let mut receiver = Receiver::new(4, 0);
        let mut got = [0; 128];
        let mut flow = [0; 8];
        for _ in 0..100_000 {
            let mut frame = [0; 8];
            let length = rng.below(9) as usize;
            for byte in &mut frame[..length] {
                *byte = rng.next() as u8;
            }
            let _ = receiver.on_frame(&frame[..length], &mut got, &mut flow);
            let _ = parse(&frame[..length]);
        }
    }

    /// Sends a whole message through a receiver, as the bus would, and returns what came out, and how
    /// long each frame was.
    fn through(sender: &mut Sender, message: &[u8], receiver: &mut Receiver, room: usize) -> (Vec<u8>, Vec<usize>) {
        let mut got = vec![0; room];
        let (mut out, mut flow) = ([0; 64], [0; 8]);
        let mut lengths = Vec::new();
        loop {
            let SendStep::Frame(length) = sender.next_frame(message, &mut out) else {
                panic!("sender stopped with the receiver still waiting");
            };
            lengths.push(length);
            match receiver.on_frame(&out[..length], &mut got, &mut flow).unwrap() {
                ReceiveStep::Finished(length) => {
                    got.truncate(length);
                    return (got, lengths);
                }
                ReceiveStep::Flow(length) => sender.on_frame(&flow[..length]).unwrap(),
                ReceiveStep::Nothing => {}
            }
        }
    }

    #[test]
    fn can_fd_frames_as_the_2016_edition_has_them() {
        let message: Vec<u8> = (1..=200).collect();
        let mut out = [0; 64];
        // A single frame past 8 bytes says its length after a zero, and is padded to a length a code says.
        let mut sender = Sender::with_frame_len(20, 64).unwrap();
        assert_eq!(sender.next_frame(&message, &mut out), SendStep::Frame(24));
        assert_eq!(&out[..2], &[0x00, 20]);
        assert_eq!(&out[2..22], &message[..20]);
        assert_eq!(&out[22..24], &[PADDING; 2]);
        // Up to 7, it's the classic single frame, unpadded.
        let mut sender = Sender::with_frame_len(7, 64).unwrap();
        assert_eq!(sender.next_frame(&message, &mut out), SendStep::Frame(8));
        assert_eq!(out[0], 7);
        // The most a single frame of 64 holds, and one more is a first frame.
        let mut sender = Sender::with_frame_len(62, 64).unwrap();
        assert_eq!(sender.next_frame(&message, &mut out), SendStep::Frame(64));
        let mut sender = Sender::with_frame_len(63, 64).unwrap();
        assert_eq!(sender.next_frame(&message, &mut out), SendStep::Frame(64));
        assert_eq!(&out[..2], &[0x10, 63]);
        // A first frame is always whole, and consecutive ones carry 63, the last padded.
        let mut sender = Sender::with_frame_len(100, 64).unwrap();
        assert_eq!(sender.next_frame(&message, &mut out), SendStep::Frame(64));
        assert_eq!(&out[..2], &[0x10, 100]);
        assert_eq!(&out[2..64], &message[..62]);
        sender.on_frame(&[0x30, 0, 0]).unwrap();
        assert_eq!(sender.next_frame(&message, &mut out), SendStep::Frame(48));
        assert_eq!(out[0], 0x21);
        assert_eq!(&out[1..39], &message[62..100]);
        assert!(out[39..48].iter().all(|byte| *byte == PADDING));
        // With frames of 12.
        let mut sender = Sender::with_frame_len(30, 12).unwrap();
        assert_eq!(sender.next_frame(&message, &mut out), SendStep::Frame(12));
        assert_eq!(&out[..2], &[0x10, 30]);
    }

    #[test]
    fn past_4095_bytes_a_first_frame_says_its_length_in_32_bits() {
        let message = vec![7; 70_000];
        let mut out = [0; 64];
        let mut sender = Sender::with_frame_len(70_000, 8).unwrap();
        assert_eq!(sender.next_frame(&message, &mut out), SendStep::Frame(8));
        assert_eq!(&out[..6], &[0x10, 0, 0, 0x01, 0x11, 0x70]);
        let mut sender = Sender::with_frame_len(4096, 64).unwrap();
        sender.next_frame(&message, &mut out);
        assert_eq!(&out[..6], &[0x10, 0, 0, 0, 0x10, 0x00]);
        // 4095 needs no escape.
        let mut sender = Sender::with_frame_len(4095, 8).unwrap();
        sender.next_frame(&message, &mut out);
        assert_eq!(&out[..2], &[0x1f, 0xff]);
        // And the 2004 edition can't.
        assert_eq!(Sender::new(4096).map(|_| ()), Err(IsoTpError::BadLength));
        for bad in [0, 7, 9, 13, 65, 128] {
            assert_eq!(
                Sender::with_frame_len(10, bad).map(|_| ()),
                Err(IsoTpError::BadLength),
                "{bad}"
            );
        }
    }

    #[test]
    fn what_the_2016_edition_does_not_allow() {
        let mut escaped_short = [PADDING; 8];
        escaped_short[..6].copy_from_slice(&[0x10, 0, 0, 0, 0x0f, 0xff]);
        let mut sf_classic_long = [PADDING; 12];
        sf_classic_long[0] = 0x05;
        let mut sf_escaped_small = [PADDING; 12];
        sf_escaped_small[..2].copy_from_slice(&[0x00, 7]);
        let mut sf_escaped_long = [PADDING; 12];
        sf_escaped_long[..2].copy_from_slice(&[0x00, 11]);
        let mut sf_escape_nibble = [PADDING; 12];
        sf_escape_nibble[..2].copy_from_slice(&[0x01, 9]);
        let mut ff_fits_single = [0; 64];
        ff_fits_single[..2].copy_from_slice(&[0x10, 62]);
        for bad in [
            // An escape for what 12 bits could say.
            &escaped_short[..],
            // A length in the first byte, in a frame past 8.
            &sf_classic_long[..],
            // What fits in 8 bytes, escaped.
            &sf_escaped_small[..],
            // Longer than the frame.
            &sf_escaped_long[..],
            &sf_escape_nibble[..],
            // A first frame that a single one would have held.
            &ff_fits_single[..],
            // First frames of no length a sender's frames can have.
            &[0x10, 100, 1, 2, 3, 4, 5, 6, 7][..],
            &[0x10, 100, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11][..],
            // An escape that's cut short.
            &[0x10, 0, 0, 0, 0x20, 0, 1, 2, 3, 4, 5, 6][..2],
        ] {
            assert_eq!(parse(bad), Err(IsoTpError::Malformed), "{bad:02x?}");
        }
    }

    #[test]
    fn a_consecutive_frame_is_as_long_as_the_first_unless_it_is_the_last() {
        let mut got = [0; 300];
        let mut flow = [0; 8];
        let mut receiver = Receiver::new(0, 0);
        let mut first = [0; 16];
        first[..2].copy_from_slice(&[0x10, 200]);
        receiver.on_frame(&first, &mut got, &mut flow).unwrap();
        // Longer than the first frame.
        let mut long = [0; 20];
        long[0] = 0x21;
        assert_eq!(
            receiver.on_frame(&long, &mut got, &mut flow),
            Err(IsoTpError::Malformed)
        );
        // Shorter, and not the last.
        assert_eq!(
            receiver.on_frame(&long[..12], &mut got, &mut flow),
            Err(IsoTpError::Malformed)
        );
        let mut receiver = Receiver::new(0, 0);
        receiver.on_frame(&first, &mut got, &mut flow).unwrap();
        assert_eq!(
            receiver.on_frame(&long[..16], &mut got, &mut flow),
            Ok(ReceiveStep::Nothing)
        );
    }

    #[test]
    fn any_frame_length_and_any_message_through_and_past_4095() {
        let mut rng = Rng::new(53);
        let lengths = [8, 12, 16, 20, 24, 32, 48, 64];
        for _ in 0..1500 {
            let frame_len = lengths[rng.below(lengths.len() as u64) as usize];
            let most = if rng.below(4) == 0 { 20_000 } else { 300 };
            let total = 1 + rng.below(most) as usize;
            let block_size = rng.below(20) as u8;
            let message: Vec<u8> = (0..total).map(|_| rng.next() as u8).collect();
            let mut sender = Sender::with_frame_len(total, frame_len).unwrap();
            let mut receiver = Receiver::new(block_size, 0);
            let (got, frames) = through(&mut sender, &message, &mut receiver, total);
            assert_eq!(got, message);
            // Every frame is one a code says, none longer than asked, and all but the last of a
            // message of several are whole.
            for length in &frames {
                assert!(*length <= frame_len && crate::can::len_to_dlc(*length).is_some());
            }
            if frames.len() > 1 {
                assert!(frames[..frames.len() - 1].iter().all(|length| *length == frame_len));
            }
        }
    }

    #[test]
    fn a_receiver_with_too_little_room_for_an_escaped_length_says_so() {
        let message = vec![1; 5000];
        let mut sender = Sender::with_frame_len(5000, 64).unwrap();
        let mut receiver = Receiver::new(0, 0);
        let mut got = vec![0; 4999];
        let (mut out, mut flow) = ([0; 64], [0; 8]);
        let SendStep::Frame(length) = sender.next_frame(&message, &mut out) else {
            panic!()
        };
        let ReceiveStep::Flow(flow_length) = receiver.on_frame(&out[..length], &mut got, &mut flow).unwrap() else {
            panic!()
        };
        assert_eq!(sender.on_frame(&flow[..flow_length]), Err(IsoTpError::Overflow));
    }

    #[test]
    fn anything_at_all_in_a_can_fd_frame_is_survived() {
        let mut rng = Rng::new(54);
        let mut receiver = Receiver::new(4, 0);
        let mut got = [0; 6000];
        let mut flow = [0; 8];
        let lengths = [0, 1, 7, 8, 12, 16, 20, 24, 32, 48, 64];
        for _ in 0..100_000 {
            let mut frame = [0; 64];
            let length = lengths[rng.below(lengths.len() as u64) as usize];
            for byte in &mut frame[..length] {
                *byte = rng.next() as u8;
            }
            // Mostly the kinds that have something to get wrong.
            frame[0] &= 0x3f;
            let _ = receiver.on_frame(&frame[..length], &mut got, &mut flow);
        }
    }
}
