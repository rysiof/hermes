//! Mailboxes between processors, as Zephyr's `mbox` class has them: small messages on numbered channels.
//!
//! The BCM2835's is the one that's here, between the ARM and the VideoCore, one 28-bit word to a message with
//! the channel in the bottom four bits, and the firmware's property interface on top: a buffer of tags, whose
//! address is the message.

use crate::regs::Regs;

/// Why a mailbox request failed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MboxError {
    InvalidChannel,
    /// A message of a size this can't send.
    TooLong,
    /// A word with bits that can't be in a message.
    Malformed,
    /// Nobody took it, or nobody answered, in as long as there was to wait.
    Timeout,
    /// Somebody else has it, and this caller can't wait.
    Busy,
    /// What came back doesn't say what was asked.
    Device,
    /// Not something this mailbox does.
    NotSupported,
    /// There's nobody at the other end to send to yet.
    NoPeer,
}

/// What's called when a message comes on a channel, with its argument and the channel: Zephyr's
/// `mbox_callback_t`, for a mailbox whose messages carry no data, or whose data has been taken already.
pub type MboxCallback = (fn(usize, u32), usize);

/// A mailbox. A device of this class has `&'static dyn Mbox` as its `api`.
pub trait Mbox: Sync {
    fn channels(&self) -> u32;
    /// The most bytes in one message.
    fn mtu(&self) -> usize;
    fn send(&self, channel: u32, message: &[u8]) -> Result<(), MboxError>;
    /// The next message waiting on a channel, if any: its size, with the bytes in `out`.
    fn receive(&self, channel: u32, out: &mut [u8]) -> Result<Option<usize>, MboxError>;
    /// Has `callback` called for each message on `channel`, or nothing with `None`, as Zephyr's
    /// `mbox_register_callback`. A mailbox that's only looked at hasn't got this.
    fn register_callback(&self, channel: u32, callback: Option<MboxCallback>) -> Result<(), MboxError> {
        let _ = (channel, callback);
        Err(MboxError::NotSupported)
    }
    /// Whether `channel`'s callback is called: Zephyr's `mbox_set_enabled`.
    fn set_enabled(&self, channel: u32, enabled: bool) -> Result<(), MboxError> {
        let _ = (channel, enabled);
        Err(MboxError::NotSupported)
    }
}

pub mod bcm2835 {
    use super::{MboxError, Regs};

    const READ: usize = 0x00;
    const STATUS: usize = 0x18;
    const WRITE: usize = 0x20;
    const STATUS_WRITE: usize = 0x38;
    const STATUS_FULL: u32 = 1 << 31;
    const STATUS_EMPTY: u32 = 1 << 30;

    pub const CHANNELS: usize = 16;
    pub const CHANNEL_PROPERTY: u32 = 8;
    const CHANNEL_MASK: u32 = 0xf;
    const POLLS: u32 = 1_000_000;

    /// The mailbox. It has one FIFO of what's come, for all the channels, so a message for one
    /// when it's looking for another has to be kept.
    pub struct Mailbox<R> {
        regs: R,
        kept: [Option<u32>; CHANNELS],
    }

    impl<R: Regs> Mailbox<R> {
        pub const fn new(regs: R) -> Self {
            Self {
                regs,
                kept: [None; CHANNELS],
            }
        }

        pub fn regs(&mut self) -> &mut R {
            &mut self.regs
        }

        /// Top 28 bits of `word`, to this channel.
        pub fn send(&mut self, channel: u32, word: u32) -> Result<(), MboxError> {
            if channel as usize >= CHANNELS {
                return Err(MboxError::InvalidChannel);
            }
            if word & CHANNEL_MASK != 0 {
                return Err(MboxError::Malformed);
            }
            if !(0..POLLS).any(|_| self.regs.read(STATUS_WRITE) & STATUS_FULL == 0) {
                return Err(MboxError::Timeout);
            }
            self.regs.write(WRITE, word | channel);
            Ok(())
        }

        /// Takes all that's come, and keeps what's for each channel. A second for one that has
        /// something waiting is lost: on these channels, one answer comes per question.
        fn drain(&mut self) {
            while self.regs.read(STATUS) & STATUS_EMPTY == 0 {
                let message = self.regs.read(READ);
                self.kept[(message & CHANNEL_MASK) as usize] = Some(message & !CHANNEL_MASK);
            }
        }

        /// What's waiting on this channel.
        pub fn receive(&mut self, channel: u32) -> Result<Option<u32>, MboxError> {
            let slot = channel as usize;
            if slot >= CHANNELS {
                return Err(MboxError::InvalidChannel);
            }
            self.drain();
            Ok(self.kept[slot].take())
        }

        /// Waits for what's waiting on this channel.
        pub fn wait(&mut self, channel: u32) -> Result<u32, MboxError> {
            for _ in 0..POLLS {
                if let Some(word) = self.receive(channel)? {
                    return Ok(word);
                }
            }
            Err(MboxError::Timeout)
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// As the manual says of it: the FIFO of what came, and a place to put what's going.
        struct Chip {
            fifo: [u32; 8],
            len: usize,
            out: Option<u32>,
            full: bool,
        }

        impl Regs for Chip {
            fn read(&mut self, offset: usize) -> u32 {
                match offset {
                    READ => {
                        let value = self.fifo[0];
                        self.fifo.copy_within(1.., 0);
                        self.len -= 1;
                        value
                    }
                    STATUS if self.len == 0 => STATUS_EMPTY,
                    STATUS_WRITE if self.full => STATUS_FULL,
                    _ => 0,
                }
            }

            fn write(&mut self, offset: usize, value: u32) {
                if offset == WRITE {
                    self.out = Some(value);
                }
            }
        }

        fn mailbox() -> Mailbox<Chip> {
            Mailbox::new(Chip {
                fifo: [0; 8],
                len: 0,
                out: None,
                full: false,
            })
        }

        #[test]
        fn a_word_goes_with_its_channel_in_the_low_bits() {
            let mut mailbox = mailbox();
            mailbox.send(8, 0x1000).unwrap();
            assert_eq!(mailbox.regs.out, Some(0x1008));
        }

        #[test]
        fn what_cannot_be_said_is_refused() {
            let mut mailbox = mailbox();
            assert_eq!(mailbox.send(16, 0), Err(MboxError::InvalidChannel));
            assert_eq!(mailbox.send(8, 1), Err(MboxError::Malformed));
            assert_eq!(mailbox.receive(16), Err(MboxError::InvalidChannel));
        }

        #[test]
        fn a_mailbox_that_stays_full_is_given_up_on() {
            let mut mailbox = mailbox();
            mailbox.regs.full = true;
            assert_eq!(mailbox.send(8, 0), Err(MboxError::Timeout));
        }

        #[test]
        fn what_comes_for_another_channel_is_kept_until_it_is_asked_for() {
            let mut mailbox = mailbox();
            mailbox.regs.fifo[0] = 0x2001;
            mailbox.regs.fifo[1] = 0x3008;
            mailbox.regs.len = 2;
            assert_eq!(mailbox.receive(8), Ok(Some(0x3000)));
            assert_eq!(mailbox.receive(8), Ok(None));
            assert_eq!(mailbox.receive(1), Ok(Some(0x2000)));
            assert_eq!(mailbox.wait(2), Err(MboxError::Timeout));
        }
    }
}

/// The Raspberry Pi firmware's interface through channel 8. A request is a buffer of 32-bit words that the
/// firmware reads and answers in place, so everything here is in terms of those.
pub mod property {
    use super::MboxError;

    const REQUEST: u32 = 0;
    const RESPONSE_OK: u32 = 0x8000_0000;
    const TAG_RESPONSE: u32 = 0x8000_0000;
    const END: u32 = 0;

    pub const GET_FIRMWARE_REVISION: u32 = 0x0000_0001;
    pub const GET_BOARD_MODEL: u32 = 0x0001_0001;
    pub const GET_BOARD_REVISION: u32 = 0x0001_0002;
    pub const GET_BOARD_MAC: u32 = 0x0001_0003;
    pub const GET_ARM_MEMORY: u32 = 0x0001_0005;
    pub const GET_VC_MEMORY: u32 = 0x0001_0006;
    pub const GET_CLOCK_STATE: u32 = 0x0003_0001;
    pub const SET_CLOCK_STATE: u32 = 0x0003_8001;
    pub const GET_CLOCK_RATE: u32 = 0x0003_0002;
    pub const SET_CLOCK_RATE: u32 = 0x0003_8002;
    pub const GET_TEMPERATURE: u32 = 0x0003_0006;

    pub const CLOCK_EMMC: u32 = 1;
    pub const CLOCK_UART: u32 = 2;
    pub const CLOCK_ARM: u32 = 3;
    pub const CLOCK_CORE: u32 = 4;

    /// The most values one tag has, in or out.
    pub const MAX_VALUES: usize = 4;
    const HEADER_WORDS: usize = 5;
    /// How many words a request takes in the buffer.
    pub const WORDS: usize = HEADER_WORDS + MAX_VALUES + 1;

    /// Lays out a request with one tag.
    pub fn build(tag: u32, values: &[u32], response_words: usize) -> Result<[u32; WORDS], MboxError> {
        let room = values.len().max(response_words);
        if room > MAX_VALUES {
            return Err(MboxError::TooLong);
        }
        let mut words = [0; WORDS];
        words[0] = ((HEADER_WORDS + room + 1) * 4) as u32;
        words[1] = REQUEST;
        words[2] = tag;
        words[3] = (room * 4) as u32;
        words[4] = (values.len() * 4) as u32;
        words[HEADER_WORDS..HEADER_WORDS + values.len()].copy_from_slice(values);
        words[HEADER_WORDS + room] = END;
        Ok(words)
    }

    /// Whether the firmware says it was understood, and if so, what it gave back. A real one doesn't mark a
    /// tag it doesn't know, and QEMU's marks it with no length, so wanting an answer covers both.
    pub fn parse(words: &[u32; WORDS], tag: u32, response_words: usize) -> Result<[u32; MAX_VALUES], MboxError> {
        let answered = (words[4] & !TAG_RESPONSE) as usize;
        if words[1] != RESPONSE_OK || words[2] != tag || words[4] & TAG_RESPONSE == 0 || answered < response_words * 4 {
            return Err(MboxError::Device);
        }
        let mut out = [0; MAX_VALUES];
        out.copy_from_slice(&words[HEADER_WORDS..HEADER_WORDS + MAX_VALUES]);
        Ok(out)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn a_request_is_laid_out_as_the_firmware_has_it() {
            let words = build(GET_CLOCK_RATE, &[CLOCK_UART], 2).unwrap();
            assert_eq!(&words[..8], &[32, 0, GET_CLOCK_RATE, 8, 4, CLOCK_UART, 0, END]);
            assert_eq!(build(GET_CLOCK_RATE, &[0; 5], 0), Err(MboxError::TooLong));
        }

        #[test]
        fn only_an_answer_to_that_says_anything() {
            let mut words = build(GET_BOARD_REVISION, &[], 1).unwrap();
            assert_eq!(parse(&words, GET_BOARD_REVISION, 1), Err(MboxError::Device));
            words[1] = RESPONSE_OK;
            assert_eq!(parse(&words, GET_BOARD_REVISION, 1), Err(MboxError::Device));
            words[4] = TAG_RESPONSE;
            assert_eq!(parse(&words, GET_BOARD_REVISION, 1), Err(MboxError::Device));
            words[4] = TAG_RESPONSE | 4;
            words[5] = 0xa02082;
            assert_eq!(parse(&words, GET_BOARD_REVISION, 1).unwrap()[0], 0xa02082);
            assert_eq!(parse(&words, GET_BOARD_MODEL, 1), Err(MboxError::Device));
        }
    }
}
