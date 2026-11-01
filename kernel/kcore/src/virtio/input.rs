//! Keyboards, mice and tablets, as Zephyr's `input` class has them. Events come in buffers given to the
//! device in advance, 8 bytes each. Nothing comes while there are none, and it drops events with a
//! complaint, so they go straight back.

use super::queue::{Buffer, SplitQueue, rings_size};
use super::{DEVICE_INPUT, SharedMemory, Transport, VirtioError, add_queue, begin, finish, read_config};
use crate::input::Event;

const EVENT_QUEUE: u16 = 0;
const STATUS_QUEUE: u16 = 1;
const QUEUE_SIZE: usize = 16;
const EVENT_SIZE: usize = 8;

const STATUS_RINGS: usize = rings_size(QUEUE_SIZE);
const BUFFERS: usize = STATUS_RINGS * 2;
/// How much shared memory one needs.
pub const MEMORY: usize = BUFFERS + QUEUE_SIZE * EVENT_SIZE;

const CONFIG_SELECT: usize = 0;
const CONFIG_SUBSELECT: usize = 1;
const CONFIG_SIZE: usize = 2;
const CONFIG_DATA: usize = 8;
const CFG_ID_NAME: u8 = 0x01;
const CFG_EV_BITS: u8 = 0x11;
/// The most a device's configuration can hold of anything.
const CONFIG_DATA_SIZE: usize = 128;

pub struct VirtioInput<T, M> {
    transport: T,
    memory: M,
    events: SplitQueue<QUEUE_SIZE>,
    _status: SplitQueue<QUEUE_SIZE>,
    /// Which buffer is in the chain with this head, as they're not handed back in any promised order.
    buffer_of: [usize; QUEUE_SIZE],
}

const fn buffer_at(index: usize) -> usize {
    BUFFERS + index * EVENT_SIZE
}

impl<T: Transport, M: SharedMemory> VirtioInput<T, M> {
    pub fn new(mut transport: T, mut memory: M) -> Result<Self, VirtioError> {
        if transport.device_id() != DEVICE_INPUT {
            return Err(VirtioError::NotFound);
        }
        if memory.size() < MEMORY {
            return Err(VirtioError::BadBuffer);
        }
        begin(&mut transport, 0)?;
        let events = add_queue(&mut transport, &mut memory, EVENT_QUEUE, 0)?;
        let status = add_queue(&mut transport, &mut memory, STATUS_QUEUE, STATUS_RINGS)?;
        finish(&mut transport);
        let mut this = Self {
            transport,
            memory,
            events,
            _status: status,
            buffer_of: [0; QUEUE_SIZE],
        };
        for index in 0..QUEUE_SIZE {
            this.give_buffer(index)?;
        }
        Ok(this)
    }

    fn give_buffer(&mut self, index: usize) -> Result<(), VirtioError> {
        let buffer = Buffer {
            offset: buffer_at(index),
            len: EVENT_SIZE as u32,
            device_writes: true,
        };
        let head = self.events.add(&mut self.memory, &[buffer])?;
        self.buffer_of[usize::from(head)] = index;
        if self.events.should_notify(&self.memory) {
            self.transport.notify(EVENT_QUEUE);
        }
        Ok(())
    }

    /// The next event that's come, if any.
    pub fn next_event(&mut self) -> Result<Option<Event>, VirtioError> {
        let Some(used) = self.events.poll_used(&self.memory)? else {
            return Ok(None);
        };
        let index = self.buffer_of[usize::from(used.head)];
        let mut bytes = [0; EVENT_SIZE];
        self.memory.read(buffer_at(index), &mut bytes);
        let whole = used.len as usize == EVENT_SIZE;
        self.give_buffer(index)?;
        if !whole {
            return Err(VirtioError::Corrupt);
        }
        Ok(Some(Event::from_bytes(bytes)))
    }

    /// What's selected by these, into `out`, with how much of it there was.
    fn config(&mut self, select: u8, subselect: u8, out: &mut [u8]) -> Result<usize, VirtioError> {
        self.transport.set_config8(CONFIG_SELECT, select);
        self.transport.set_config8(CONFIG_SUBSELECT, subselect);
        read_config(&self.transport, |transport| {
            let size = usize::from(transport.config8(CONFIG_SIZE)).min(CONFIG_DATA_SIZE);
            let copied = size.min(out.len());
            let mut bytes = [0; CONFIG_DATA_SIZE];
            for (offset, byte) in bytes[..copied].iter_mut().enumerate() {
                *byte = transport.config8(CONFIG_DATA + offset);
            }
            (size, bytes)
        })
        .map(|(size, bytes)| {
            let copied = size.min(out.len());
            out[..copied].copy_from_slice(&bytes[..copied]);
            size
        })
    }

    /// What it calls itself, as far as there's room for it.
    pub fn name(&mut self, out: &mut [u8]) -> Result<usize, VirtioError> {
        let size = self.config(CFG_ID_NAME, 0, out)?.min(out.len());
        // QEMU's counts the zero on the end.
        Ok(out[..size].iter().position(|byte| *byte == 0).unwrap_or(size))
    }

    /// Whether it can make events of this type and code.
    pub fn has_event(&mut self, kind: u16, code: u16) -> Result<bool, VirtioError> {
        let mut bits = [0; CONFIG_DATA_SIZE];
        let size = self.config(CFG_EV_BITS, kind as u8, &mut bits)?;
        let byte = usize::from(code) / 8;
        Ok(byte < size && bits[byte] & 1 << (code % 8) != 0)
    }
}
