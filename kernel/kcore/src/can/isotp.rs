//! Messages longer than a CAN frame, by ISO 15765-2, after Zephyr's `subsys/canbus/isotp`: up to 4095 bytes, cut
//! into frames that the receiver paces with flow control. Normal addressing, on classic CAN, with no padding.
//! These are machines, and `hermes::isotp` has the controller and the clock.

/// The most a message can be, in the 12 bits a first frame has to say so.
pub const MAX_MESSAGE: usize = 4095;
const SINGLE_MAX: usize = 7;
const FIRST_DATA: usize = 6;
const CONSECUTIVE_DATA: usize = 7;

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
        total: u16,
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

/// Works out what a frame's bytes are.
pub fn parse(frame: &[u8]) -> Result<Pci<'_>, IsoTpError> {
    let (&first, rest) = frame.split_first().ok_or(IsoTpError::Malformed)?;
    let low = first & 0xf;
    match first >> 4 {
        0 => {
            let length = usize::from(low);
            if length == 0 || length > SINGLE_MAX || length > rest.len() {
                return Err(IsoTpError::Malformed);
            }
            Ok(Pci::Single(&rest[..length]))
        }
        1 => {
            let (&high, data) = rest.split_first().ok_or(IsoTpError::Malformed)?;
            let total = u16::from(low) << 8 | u16::from(high);
            // Anything that would fit in a single frame had to be one.
            if usize::from(total) <= SINGLE_MAX || data.len() != FIRST_DATA {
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

/// Sending one message.
#[derive(Clone, Copy, Debug)]
pub struct Sender {
    total: usize,
    sent: usize,
    next_index: u8,
    /// Frames left before more flow control is needed, or `None` for no limit.
    credit: Option<u8>,
    waiting: bool,
    began: bool,
    /// What the receiver asked for, to wait between frames.
    separation: u8,
}

impl Sender {
    pub const fn new(total: usize) -> Result<Self, IsoTpError> {
        if total == 0 || total > MAX_MESSAGE {
            return Err(IsoTpError::BadLength);
        }
        Ok(Self {
            total,
            sent: 0,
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

    /// The next frame's bytes, if one can go now. `message` has to be the same each time.
    pub fn next_frame(&mut self, message: &[u8], out: &mut [u8; 8]) -> SendStep {
        if !self.began {
            self.began = true;
            if self.total <= SINGLE_MAX {
                out[0] = self.total as u8;
                out[1..=self.total].copy_from_slice(&message[..self.total]);
                self.sent = self.total;
                return SendStep::Frame(1 + self.total);
            }
            out[0] = 0x10 | (self.total >> 8) as u8;
            out[1] = self.total as u8;
            out[2..8].copy_from_slice(&message[..FIRST_DATA]);
            self.sent = FIRST_DATA;
            self.waiting = true;
            return SendStep::Frame(8);
        }
        if self.sent == self.total {
            return SendStep::Finished;
        }
        if self.waiting {
            return SendStep::WaitForFlow;
        }
        let length = (self.total - self.sent).min(CONSECUTIVE_DATA);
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
        SendStep::Frame(1 + length)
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
            next_index: 1,
            block_size,
            separation,
            credit: 0,
            began: false,
        }
    }

    const fn write_flow(&self, status: u8, out: &mut [u8; 8]) -> usize {
        out[0] = 0x30 | status;
        out[1] = self.block_size;
        out[2] = self.separation;
        3
    }

    /// Takes a frame from the sender, and puts what's in it in `message`.
    pub fn on_frame(&mut self, frame: &[u8], message: &mut [u8], out: &mut [u8; 8]) -> Result<ReceiveStep, IsoTpError> {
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
                let total = usize::from(total);
                if total > message.len() {
                    // It's told it can't, rather than waiting for it to time out.
                    return Ok(ReceiveStep::Flow(self.write_flow(2, out)));
                }
                self.began = true;
                self.total = total;
                message[..data.len()].copy_from_slice(data);
                self.received = data.len();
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
                self.next_index = (self.next_index + 1) & 0xf;
                let length = data.len().min(self.total - self.received);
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
}
