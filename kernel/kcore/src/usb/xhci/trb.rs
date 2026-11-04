//! Transfer Request Blocks, section 6.4 of xHCI 1.2: 16 bytes each, a 64-bit parameter, a status word and a
//! control word whose bit 0 is the cycle bit that says whose it is.

pub const SIZE: usize = 16;

pub const NORMAL: u32 = 1;
pub const SETUP: u32 = 2;
pub const DATA: u32 = 3;
pub const STATUS: u32 = 4;
pub const LINK: u32 = 6;
pub const NO_OP: u32 = 8;
pub const ENABLE_SLOT: u32 = 9;
pub const DISABLE_SLOT: u32 = 10;
pub const ADDRESS_DEVICE: u32 = 11;
pub const CONFIGURE_ENDPOINT: u32 = 12;
pub const EVALUATE_CONTEXT: u32 = 13;
pub const RESET_ENDPOINT: u32 = 14;
pub const STOP_ENDPOINT: u32 = 15;
pub const SET_TR_DEQUEUE: u32 = 16;
pub const NO_OP_COMMAND: u32 = 23;
pub const TRANSFER_EVENT: u32 = 32;
pub const COMMAND_COMPLETION: u32 = 33;
pub const PORT_STATUS_CHANGE: u32 = 34;
pub const HOST_CONTROLLER_EVENT: u32 = 37;

pub const CYCLE: u32 = 1 << 0;
/// On a link TRB, Toggle Cycle: the consumer's cycle state flips as it follows it.
pub const TOGGLE_CYCLE: u32 = 1 << 1;
pub const INTERRUPT_ON_SHORT: u32 = 1 << 2;
pub const CHAIN: u32 = 1 << 4;
pub const INTERRUPT_ON_COMPLETION: u32 = 1 << 5;
pub const IMMEDIATE_DATA: u32 = 1 << 6;
/// On a data or status stage, which way it goes.
pub const DIRECTION_IN: u32 = 1 << 16;
/// A setup stage's Transfer Type.
pub const TRANSFER_NO_DATA: u32 = 0 << 16;
pub const TRANSFER_OUT: u32 = 2 << 16;
pub const TRANSFER_IN: u32 = 3 << 16;

/// Completion codes, section 6.4.5.
pub mod code {
    pub const SUCCESS: u8 = 1;
    pub const DATA_BUFFER: u8 = 2;
    pub const BABBLE: u8 = 3;
    pub const TRANSACTION: u8 = 4;
    pub const TRB: u8 = 5;
    pub const STALL: u8 = 6;
    pub const NO_SLOTS: u8 = 9;
    pub const SLOT_NOT_ENABLED: u8 = 11;
    pub const ENDPOINT_NOT_ENABLED: u8 = 12;
    pub const SHORT_PACKET: u8 = 13;
    pub const PARAMETER: u8 = 17;
    pub const CONTEXT_STATE: u8 = 19;
    pub const EVENT_RING_FULL: u8 = 21;
    pub const STOPPED: u8 = 26;
    pub const STOPPED_LENGTH_INVALID: u8 = 27;
    pub const STOPPED_SHORT_PACKET: u8 = 28;
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Trb {
    pub parameter: u64,
    pub status: u32,
    pub control: u32,
}

impl Trb {
    pub const fn new(kind: u32, parameter: u64, status: u32, flags: u32) -> Self {
        Self {
            parameter,
            status,
            control: kind << 10 | flags,
        }
    }

    pub const fn kind(&self) -> u32 {
        self.control >> 10 & 0x3f
    }

    pub const fn cycle(&self) -> bool {
        self.control & CYCLE != 0
    }

    /// An event's completion code.
    pub const fn code(&self) -> u8 {
        (self.status >> 24) as u8
    }

    /// An event's slot.
    pub const fn slot(&self) -> u8 {
        (self.control >> 24) as u8
    }

    /// A transfer event's endpoint, as a Device Context Index.
    pub const fn endpoint(&self) -> u8 {
        (self.control >> 16 & 0x1f) as u8
    }

    /// A transfer event's residue: how much of the TRB it points to wasn't moved.
    pub const fn residue(&self) -> u32 {
        self.status & 0x00ff_ffff
    }

    /// A port status change event's port, from 1.
    pub const fn port(&self) -> u8 {
        (self.parameter >> 24) as u8
    }

    pub const fn with_slot(self, slot: u8) -> Self {
        Self {
            control: self.control | (slot as u32) << 24,
            ..self
        }
    }

    pub const fn with_endpoint(self, dci: u8) -> Self {
        Self {
            control: self.control | (dci as u32) << 16,
            ..self
        }
    }

    pub fn words(&self) -> [u32; 4] {
        [
            self.parameter as u32,
            (self.parameter >> 32) as u32,
            self.status,
            self.control,
        ]
    }

    pub fn from_words(words: [u32; 4]) -> Self {
        Self {
            parameter: u64::from(words[1]) << 32 | u64::from(words[0]),
            status: words[2],
            control: words[3],
        }
    }

    /// A setup stage, with its 8 bytes in the TRB itself.
    pub fn setup(setup: [u8; 8], transfer: u32) -> Self {
        Self::new(SETUP, u64::from_le_bytes(setup), 8, IMMEDIATE_DATA | transfer)
    }

    /// A data stage, which says if it comes short, so that how much came is known.
    pub fn data(buffer: u64, length: u32, is_in: bool) -> Self {
        Self::new(
            DATA,
            buffer,
            length,
            INTERRUPT_ON_SHORT | if is_in { DIRECTION_IN } else { 0 },
        )
    }

    /// A status stage, the other way from the data, or IN with none, and the end of the transfer.
    pub fn status_stage(is_in: bool) -> Self {
        Self::new(
            STATUS,
            0,
            0,
            INTERRUPT_ON_COMPLETION | if is_in { DIRECTION_IN } else { 0 },
        )
    }

    /// A bulk or interrupt transfer of one buffer.
    pub fn normal(buffer: u64, length: u32) -> Self {
        Self::new(NORMAL, buffer, length, INTERRUPT_ON_SHORT | INTERRUPT_ON_COMPLETION)
    }
}
