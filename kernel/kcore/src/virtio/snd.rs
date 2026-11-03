//! Virtio's sound device, from section 5.14 of the specification: a control queue for questions and
//! commands, an event queue, and a queue each for playing and capturing. A stream is set up with
//! `SET_PARAMS` and `PREPARE`, then `START`ed and `STOP`ped, and `RELEASE` hands back whatever the device
//! still holds. Each block of samples is one request: a header naming the stream, the samples, and a status
//! the device writes when it's done with them, which for playing means it has taken them, not that they've
//! been heard.
//!
//! This is the I2S class's state machine on top of that. A block written goes to the device at once, so
//! however many slots there are is how far ahead playing can be, and each slot is a period: the latency a
//! writer chooses is the period times how many it keeps queued. The device interrupts when it's used one,
//! and [`VirtioSound::service`] takes them back.
//!
//! Commands are sent and waited for from the thread asking, by polling, as they're answered in microseconds
//! and they're the only thing that can't be done from an interrupt. So the end of a drain, which happens in
//! an interrupt, leaves the device's stream running with nothing to play, and it's stopped by whatever
//! comes next from a thread.

use super::queue::{Buffer, LINE, SplitQueue, rings_size};
use super::{DEVICE_SOUND, SharedMemory, Transport, VirtioError, add_queue, begin, finish, read_config, wait_used};
use crate::audio::codec::{Channel, CodecError, Property, SoftCodec};
use crate::audio::{Action, AudioError, Config, Direction, Events, Format, State, Stats, Stream, Trigger};

const CONTROL_QUEUE: u16 = 0;
const EVENT_QUEUE: u16 = 1;
const TX_QUEUE: u16 = 2;
const RX_QUEUE: u16 = 3;

/// Blocks each way. A block sent is three descriptors, and one received two.
pub const SLOTS: usize = 8;
/// The biggest period, in bytes: 21 ms of 48 kHz stereo at 16 bits.
pub const MAX_PERIOD: usize = 4096;
/// Streams whose information is kept. QEMU has one each way.
pub const MAX_STREAMS: usize = 4;
const CONTROL_SIZE: usize = 4;
const EVENT_SIZE: usize = 8;
const TX_SIZE: usize = 32;
const RX_SIZE: usize = 16;

const EVENT_RINGS_AT: usize = rings_size(CONTROL_SIZE);
const TX_RINGS_AT: usize = EVENT_RINGS_AT + rings_size(EVENT_SIZE);
const RX_RINGS_AT: usize = TX_RINGS_AT + rings_size(TX_SIZE);
/// What the CPU writes and the device reads, each on lines of its own: see `LINE`.
const REQUEST_AT: usize = RX_RINGS_AT + rings_size(RX_SIZE);
const REQUEST_SIZE: usize = 24;
const RESPONSE_AT: usize = REQUEST_AT + LINE;
const RESPONSE_SIZE: usize = 4 + PCM_INFO_SIZE * MAX_STREAMS;
const EVENTS_AT: usize = RESPONSE_AT + RESPONSE_SIZE.next_multiple_of(LINE);
const EVENT_BYTES: usize = 8;
const TX_HEADER_AT: usize = EVENTS_AT + (EVENT_BYTES * EVENT_SIZE).next_multiple_of(LINE);
const RX_HEADER_AT: usize = TX_HEADER_AT + LINE;
const TX_STATUS_AT: usize = RX_HEADER_AT + LINE;
const STATUS_BYTES: usize = 8;
const TX_DATA_AT: usize = TX_STATUS_AT + SLOTS * LINE;
/// Received samples, and the status after them, which the device puts at the end of what it was given.
const RX_DATA_AT: usize = TX_DATA_AT + SLOTS * MAX_PERIOD;
const RX_SLOT: usize = (MAX_PERIOD + STATUS_BYTES).next_multiple_of(LINE);
/// How much shared memory one needs.
pub const MEMORY: usize = RX_DATA_AT + SLOTS * RX_SLOT;

// What the CPU writes and what the device writes never share a line, and the whole is a size a static can be.
const _: () = assert!(RESPONSE_AT >= REQUEST_AT + REQUEST_SIZE);
const _: () = assert!(MAX_PERIOD.is_multiple_of(LINE) && RX_SLOT.is_multiple_of(LINE));
const _: () = assert!(MEMORY < 80 * 1024);

const CONFIG_JACKS: usize = 0;
const CONFIG_STREAMS: usize = 4;
const CONFIG_CHMAPS: usize = 8;

const R_JACK_INFO: u32 = 1;
const R_PCM_INFO: u32 = 0x0100;
const R_PCM_SET_PARAMS: u32 = 0x0101;
const R_PCM_PREPARE: u32 = 0x0102;
const R_PCM_RELEASE: u32 = 0x0103;
const R_PCM_START: u32 = 0x0104;
const R_PCM_STOP: u32 = 0x0105;
const R_CHMAP_INFO: u32 = 0x0200;
const EVT_PCM_XRUN: u32 = 0x1101;
const S_OK: u32 = 0x8000;
const S_NOT_SUPP: u32 = 0x8002;

const D_OUTPUT: u8 = 0;
#[cfg(test)]
const D_INPUT: u8 = 1;
const PCM_INFO_SIZE: usize = 32;
const JACK_INFO_SIZE: usize = 24;
const CHMAP_INFO_SIZE: usize = 24;

const FMT_S16: u8 = 5;
const FMT_S32: u8 = 17;
/// The rates the specification numbers, in order.
pub const RATES: [u32; 14] = [
    5512, 8000, 11025, 16000, 22050, 32000, 44100, 48000, 64000, 88200, 96000, 176400, 192000, 384000,
];

const fn format_code(format: Format) -> u8 {
    match format {
        Format::S16 => FMT_S16,
        Format::S32 => FMT_S32,
    }
}

fn rate_code(rate: u32) -> Option<u8> {
    RATES.iter().position(|&r| r == rate).map(|i| i as u8)
}

fn le32(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

fn le64(bytes: &[u8], at: usize) -> u64 {
    u64::from(le32(bytes, at)) | u64::from(le32(bytes, at + 4)) << 32
}

/// A stream's number and what it can do, if there's one that way.
pub type StreamInfo = Option<(u32, PcmInfo)>;

/// What a stream says it can do.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct PcmInfo {
    pub formats: u64,
    pub rates: u64,
    pub output: bool,
    pub channels_min: u8,
    pub channels_max: u8,
}

impl PcmInfo {
    fn parse(bytes: &[u8]) -> Self {
        Self {
            formats: le64(bytes, 8),
            rates: le64(bytes, 16),
            output: bytes[24] == D_OUTPUT,
            channels_min: bytes[25],
            channels_max: bytes[26],
        }
    }

    pub fn supports(&self, config: &Config) -> bool {
        let format = self.formats & 1 << format_code(config.format) != 0;
        let rate = rate_code(config.rate).is_some_and(|code| self.rates & 1 << code != 0);
        format && rate && (self.channels_min..=self.channels_max).contains(&config.channels)
    }
}

/// What a device says about itself: how many jacks, streams and channel maps, and the first jack's
/// connection and the first map's channels, where it answers.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Description {
    pub jacks: u32,
    pub streams: u32,
    pub chmaps: u32,
    pub jack_connected: Option<bool>,
    /// Channels and the first two positions, in the specification's numbering.
    pub chmap: Option<(u8, [u8; 2])>,
}

fn query(code: u32, start: u32, count: u32, size: usize) -> [u8; 16] {
    let mut bytes = [0; 16];
    bytes[0..4].copy_from_slice(&code.to_le_bytes());
    bytes[4..8].copy_from_slice(&start.to_le_bytes());
    bytes[8..12].copy_from_slice(&count.to_le_bytes());
    bytes[12..16].copy_from_slice(&(size as u32).to_le_bytes());
    bytes
}

fn pcm_command(code: u32, stream: u32) -> [u8; 8] {
    let mut bytes = [0; 8];
    bytes[0..4].copy_from_slice(&code.to_le_bytes());
    bytes[4..8].copy_from_slice(&stream.to_le_bytes());
    bytes
}

/// A stream's parameters: the buffer is every slot's worth, and the period one.
fn set_params(stream: u32, config: &Config) -> Result<[u8; 24], AudioError> {
    let mut bytes = [0; 24];
    bytes[0..4].copy_from_slice(&R_PCM_SET_PARAMS.to_le_bytes());
    bytes[4..8].copy_from_slice(&stream.to_le_bytes());
    bytes[8..12].copy_from_slice(&((config.block_size * config.depth(SLOTS)) as u32).to_le_bytes());
    bytes[12..16].copy_from_slice(&(config.block_size as u32).to_le_bytes());
    bytes[20] = config.channels;
    bytes[21] = format_code(config.format);
    bytes[22] = rate_code(config.rate).ok_or(AudioError::NotSupported)?;
    Ok(bytes)
}

/// Where a slot is, and since when.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Slot {
    Free,
    /// With the device since this time.
    Posted(u64),
    /// Received, this long, waiting to be read.
    Filled(usize),
}

/// One direction: its state, its stream on the device, and its slots.
struct Way {
    stream: Stream,
    id: Option<u32>,
    info: PcmInfo,
    slots: [Slot; SLOTS],
    /// Which slot each head of the queue is for.
    by_head: [u8; 32],
    /// Filled slots in the order they came, for reading in that order.
    filled: [u8; SLOTS],
    filled_head: usize,
    filled_count: usize,
    /// Prepared on the device, and started.
    prepared: bool,
    started: bool,
    /// Started on the device, but with the stream no longer running here: stopped by the next command.
    stop_owed: bool,
}

impl Way {
    const fn new(direction: Direction) -> Self {
        Self {
            stream: Stream::new(direction),
            id: None,
            info: PcmInfo {
                formats: 0,
                rates: 0,
                output: false,
                channels_min: 0,
                channels_max: 0,
            },
            slots: [Slot::Free; SLOTS],
            by_head: [0; 32],
            filled: [0; SLOTS],
            filled_head: 0,
            filled_count: 0,
            prepared: false,
            started: false,
            stop_owed: false,
        }
    }

    fn posted(&self) -> usize {
        self.slots.iter().filter(|s| matches!(s, Slot::Posted(_))).count()
    }

    /// One that's free, if the configuration lets another be used.
    fn free_slot(&self) -> Option<usize> {
        let depth = self.stream.config().map_or(SLOTS, |c| c.depth(SLOTS));
        let used = self.slots.iter().filter(|&&s| s != Slot::Free).count();
        if used >= depth {
            return None;
        }
        self.slots.iter().position(|&s| s == Slot::Free)
    }

    /// What was with the device is back. What's been received and not read is kept, unless `all`.
    fn forget(&mut self, all: bool) {
        for slot in &mut self.slots {
            if all || matches!(slot, Slot::Posted(_)) {
                *slot = Slot::Free;
            }
        }
        if all {
            self.filled_count = 0;
        }
    }
}

pub struct VirtioSound<T, M> {
    transport: T,
    memory: M,
    control: SplitQueue<CONTROL_SIZE>,
    events: SplitQueue<EVENT_SIZE>,
    tx: SplitQueue<TX_SIZE>,
    rx: SplitQueue<RX_SIZE>,
    output: Way,
    input: Way,
    description: Description,
    /// Which event buffer each head of the event queue is.
    event_by_head: [u8; EVENT_SIZE],
    codec: SoftCodec,
    broken: bool,
}

impl<T: Transport, M: SharedMemory> VirtioSound<T, M> {
    pub fn new(mut transport: T, mut memory: M) -> Result<Self, VirtioError> {
        if transport.device_id() != DEVICE_SOUND {
            return Err(VirtioError::NotFound);
        }
        if memory.size() < MEMORY {
            return Err(VirtioError::BadBuffer);
        }
        begin(&mut transport, 0)?;
        let (jacks, streams, chmaps) = read_config(&transport, |t| {
            (
                t.config32(CONFIG_JACKS),
                t.config32(CONFIG_STREAMS),
                t.config32(CONFIG_CHMAPS),
            )
        })?;
        let control = add_queue(&mut transport, &mut memory, CONTROL_QUEUE, 0)?;
        let mut events = add_queue(&mut transport, &mut memory, EVENT_QUEUE, EVENT_RINGS_AT)?;
        let mut tx = add_queue(&mut transport, &mut memory, TX_QUEUE, TX_RINGS_AT)?;
        let mut rx = add_queue(&mut transport, &mut memory, RX_QUEUE, RX_RINGS_AT)?;
        if usize::from(tx.size()) < 3 * SLOTS || usize::from(rx.size()) < 2 * SLOTS {
            return Err(VirtioError::Unsupported);
        }
        // Commands are waited for, so only these interrupt.
        events.enable_interrupts(&mut memory);
        tx.enable_interrupts(&mut memory);
        rx.enable_interrupts(&mut memory);
        finish(&mut transport);
        let mut sound = Self {
            transport,
            memory,
            control,
            events,
            tx,
            rx,
            output: Way::new(Direction::Tx),
            input: Way::new(Direction::Rx),
            description: Description {
                jacks,
                streams,
                chmaps,
                ..Description::default()
            },
            event_by_head: [0; EVENT_SIZE],
            codec: SoftCodec::new(),
            broken: false,
        };
        for index in 0..sound.events.size() as usize {
            sound.post_event(index)?;
        }
        sound.find_streams().map_err(|_| VirtioError::Device)?;
        sound.describe();
        Ok(sound)
    }

    pub fn description(&self) -> Description {
        self.description
    }

    /// The streams the driver uses, out and in, and what they can do.
    pub fn streams(&self) -> (StreamInfo, StreamInfo) {
        (
            self.output.id.map(|id| (id, self.output.info)),
            self.input.id.map(|id| (id, self.input.info)),
        )
    }

    fn post_event(&mut self, index: usize) -> Result<(), VirtioError> {
        let buffer = Buffer {
            offset: EVENTS_AT + index * EVENT_BYTES,
            len: EVENT_BYTES as u32,
            device_writes: true,
        };
        let head = self.events.add(&mut self.memory, &[buffer])?;
        self.event_by_head[usize::from(head)] = index as u8;
        if self.events.should_notify(&self.memory) {
            self.transport.notify(EVENT_QUEUE);
        }
        Ok(())
    }

    fn fail(&mut self) -> AudioError {
        self.broken = true;
        AudioError::Device
    }

    /// Sends a command and waits for its answer, whose status is checked and whose body is left at
    /// `RESPONSE_AT + 4`.
    fn command(&mut self, request: &[u8], response: usize) -> Result<(), AudioError> {
        if self.broken {
            return Err(AudioError::Device);
        }
        assert!(request.len() <= REQUEST_SIZE && response <= RESPONSE_SIZE - 4);
        self.memory.write(REQUEST_AT, request);
        // A status that says nothing until the device has, for one that never answers.
        self.memory.write(RESPONSE_AT, &[0; 4]);
        let buffers = [
            Buffer {
                offset: REQUEST_AT,
                len: request.len() as u32,
                device_writes: false,
            },
            Buffer {
                offset: RESPONSE_AT,
                len: (4 + response) as u32,
                device_writes: true,
            },
        ];
        if self.control.add(&mut self.memory, &buffers).is_err() {
            return Err(self.fail());
        }
        if self.control.should_notify(&self.memory) {
            self.transport.notify(CONTROL_QUEUE);
        }
        if wait_used::<T, M, CONTROL_SIZE>(&mut self.control, &self.memory).is_err() {
            return Err(self.fail());
        }
        match self.memory.load32(RESPONSE_AT) {
            S_OK => Ok(()),
            S_NOT_SUPP => Err(AudioError::NotSupported),
            _ => Err(AudioError::Device),
        }
    }

    fn find_streams(&mut self) -> Result<(), AudioError> {
        let count = (self.description.streams as usize).min(MAX_STREAMS);
        if count == 0 {
            return Ok(());
        }
        self.command(
            &query(R_PCM_INFO, 0, count as u32, PCM_INFO_SIZE),
            count * PCM_INFO_SIZE,
        )?;
        let mut bytes = [0; PCM_INFO_SIZE * MAX_STREAMS];
        self.memory.read(RESPONSE_AT + 4, &mut bytes[..count * PCM_INFO_SIZE]);
        for id in 0..count {
            let info = PcmInfo::parse(&bytes[id * PCM_INFO_SIZE..]);
            let way = if info.output { &mut self.output } else { &mut self.input };
            if way.id.is_none() && info.channels_min > 0 && info.channels_min <= info.channels_max {
                way.id = Some(id as u32);
                way.info = info;
            }
        }
        Ok(())
    }

    /// The first jack and channel map, for what the device says about them. Neither is needed to play, so
    /// a device that won't say is only noted.
    fn describe(&mut self) {
        if self.description.jacks > 0
            && self
                .command(&query(R_JACK_INFO, 0, 1, JACK_INFO_SIZE), JACK_INFO_SIZE)
                .is_ok()
        {
            let mut jack = [0; JACK_INFO_SIZE];
            self.memory.read(RESPONSE_AT + 4, &mut jack);
            self.description.jack_connected = Some(jack[16] != 0);
        }
        if self.description.chmaps > 0
            && self
                .command(&query(R_CHMAP_INFO, 0, 1, CHMAP_INFO_SIZE), CHMAP_INFO_SIZE)
                .is_ok()
        {
            let mut map = [0; CHMAP_INFO_SIZE];
            self.memory.read(RESPONSE_AT + 4, &mut map);
            self.description.chmap = Some((map[5], [map[6], map[7]]));
        }
    }

    fn way(&mut self, direction: Direction) -> &mut Way {
        match direction {
            Direction::Tx => &mut self.output,
            Direction::Rx => &mut self.input,
        }
    }

    fn stream_command(&mut self, direction: Direction, code: u32) -> Result<(), AudioError> {
        let id = self.way(direction).id.ok_or(AudioError::NotSupported)?;
        self.command(&pcm_command(code, id), 0)
    }

    /// Stops the device's stream if a drain or an underrun left it running.
    fn settle(&mut self, direction: Direction) -> Result<(), AudioError> {
        if self.way(direction).stop_owed {
            self.way(direction).stop_owed = false;
            self.way(direction).started = false;
            self.stream_command(direction, R_PCM_STOP)?;
        }
        Ok(())
    }

    /// Has the device give back everything it holds, and forgets it, and what's been received too if `all`.
    fn release(&mut self, direction: Direction, all: bool) -> Result<(), AudioError> {
        if self.way(direction).started {
            self.way(direction).started = false;
            self.stream_command(direction, R_PCM_STOP)?;
        }
        self.way(direction).stop_owed = false;
        if self.way(direction).prepared {
            self.way(direction).prepared = false;
            self.stream_command(direction, R_PCM_RELEASE)?;
        }
        // Releasing has the device finish every request for the stream, which it may do after answering.
        let mut outstanding = u16::MAX;
        for _ in 0..T::POLLS {
            let reaped = match direction {
                Direction::Tx => self.tx.poll_used(&self.memory).map(|_| self.tx.outstanding()),
                Direction::Rx => self.rx.poll_used(&self.memory).map(|_| self.rx.outstanding()),
            };
            match reaped {
                Ok(0) => {
                    outstanding = 0;
                    break;
                }
                Ok(_) => self.memory.barrier(),
                Err(_) => return Err(self.fail()),
            }
        }
        if outstanding != 0 {
            return Err(self.fail());
        }
        self.way(direction).forget(all);
        Ok(())
    }

    fn prepare(&mut self, direction: Direction) -> Result<(), AudioError> {
        let config = self.way(direction).stream.config().ok_or(AudioError::InvalidState)?;
        let id = self.way(direction).id.ok_or(AudioError::NotSupported)?;
        self.command(&set_params(id, &config)?, 0)?;
        self.stream_command(direction, R_PCM_PREPARE)?;
        self.way(direction).prepared = true;
        Ok(())
    }

    pub fn configure(&mut self, direction: Direction, config: &Config) -> Result<(), AudioError> {
        self.way(direction).stream.may_configure()?;
        let way = self.way(direction);
        if config.rate != 0 {
            config.check()?;
            if way.id.is_none() || config.block_size > MAX_PERIOD || !way.info.supports(config) {
                return Err(AudioError::NotSupported);
            }
        }
        self.release(direction, true)?;
        if config.rate == 0 {
            self.way(direction).stream.configured(*config);
            return Ok(());
        }
        // Configured here first, so that preparing has it.
        self.way(direction).stream.configured(*config);
        if let Err(error) = self.prepare(direction) {
            self.way(direction).stream.configured(Config { rate: 0, ..*config });
            return Err(error);
        }
        Ok(())
    }

    pub fn config(&self, direction: Direction) -> Option<Config> {
        match direction {
            Direction::Tx => self.output.stream.config(),
            Direction::Rx => self.input.stream.config(),
        }
    }

    pub fn state(&self, direction: Direction) -> State {
        match direction {
            Direction::Tx => self.output.stream.state(),
            Direction::Rx => self.input.stream.state(),
        }
    }

    pub fn stats(&self, direction: Direction) -> Stats {
        match direction {
            Direction::Tx => self.output.stream.stats(),
            Direction::Rx => self.input.stream.stats(),
        }
    }

    /// Gives a block to the device to play when it's started, or straight away if it is.
    pub fn write(&mut self, block: &[u8], now: u64) -> Result<(), AudioError> {
        self.output.stream.may_write(block.len())?;
        if self.broken {
            return Err(AudioError::Device);
        }
        self.settle(Direction::Tx)?;
        let slot = self.output.free_slot().ok_or(AudioError::Full)?;
        let data_at = TX_DATA_AT + slot * MAX_PERIOD;
        self.copy_in(data_at, block);
        let buffers = [
            Buffer {
                offset: TX_HEADER_AT,
                len: 4,
                device_writes: false,
            },
            Buffer {
                offset: data_at,
                len: block.len() as u32,
                device_writes: false,
            },
            Buffer {
                offset: TX_STATUS_AT + slot * LINE,
                len: STATUS_BYTES as u32,
                device_writes: true,
            },
        ];
        let id = self.output.id.ok_or(AudioError::NotSupported)?;
        self.memory.write(TX_HEADER_AT, &id.to_le_bytes());
        let Ok(head) = self.tx.add(&mut self.memory, &buffers) else {
            return Err(self.fail());
        };
        self.output.slots[slot] = Slot::Posted(now);
        self.output.by_head[usize::from(head)] = slot as u8;
        let posted = self.output.posted();
        self.output.stream.note_queued(posted);
        if self.tx.should_notify(&self.memory) {
            self.transport.notify(TX_QUEUE);
        }
        Ok(())
    }

    /// Copies a block to where the device reads it, through the codec's gains, a piece at a time.
    fn copy_in(&mut self, at: usize, block: &[u8]) {
        let Some(config) = self.output.stream.config() else {
            return;
        };
        if self.codec.is_unity(true) {
            self.memory.write(at, block);
            return;
        }
        const PIECE: usize = 64;
        let mut piece = [0; PIECE];
        for (index, chunk) in block.chunks(PIECE).enumerate() {
            let piece = &mut piece[..chunk.len()];
            piece.copy_from_slice(chunk);
            let first = index * PIECE / config.format.bytes();
            self.codec.process(true, config.format, config.channels, first, piece);
            self.memory.write(at + index * PIECE, piece);
        }
    }

    pub fn set_property(&mut self, property: Property, channel: Channel) -> Result<(), CodecError> {
        self.codec.set_property(property, channel)
    }

    pub fn apply_properties(&mut self) {
        self.codec.apply_properties();
    }

    fn post_rx(&mut self, slot: usize, now: u64) -> Result<(), AudioError> {
        let config = self.input.stream.config().ok_or(AudioError::InvalidState)?;
        let id = self.input.id.ok_or(AudioError::NotSupported)?;
        self.memory.write(RX_HEADER_AT, &id.to_le_bytes());
        let buffers = [
            Buffer {
                offset: RX_HEADER_AT,
                len: 4,
                device_writes: false,
            },
            Buffer {
                offset: RX_DATA_AT + slot * RX_SLOT,
                len: (config.block_size + STATUS_BYTES) as u32,
                device_writes: true,
            },
        ];
        let Ok(head) = self.rx.add(&mut self.memory, &buffers) else {
            return Err(self.fail());
        };
        self.input.slots[slot] = Slot::Posted(now);
        self.input.by_head[usize::from(head)] = slot as u8;
        Ok(())
    }

    fn notify_rx(&mut self) {
        if self.rx.should_notify(&self.memory) {
            self.transport.notify(RX_QUEUE);
        }
    }

    /// The oldest block received, if there is one, and puts its slot back for the device to fill.
    pub fn read(&mut self, out: &mut [u8], now: u64) -> Result<usize, AudioError> {
        if self.input.filled_count == 0 {
            self.input.stream.may_wait_to_read()?;
            return Err(if self.broken {
                AudioError::Device
            } else {
                AudioError::Full
            });
        }
        let slot = usize::from(self.input.filled[self.input.filled_head]);
        self.input.filled_head = (self.input.filled_head + 1) % SLOTS;
        self.input.filled_count -= 1;
        let Slot::Filled(len) = self.input.slots[slot] else {
            return Err(self.fail());
        };
        let len = len.min(out.len());
        self.memory.read(RX_DATA_AT + slot * RX_SLOT, &mut out[..len]);
        if let Some(config) = self.input.stream.config() {
            self.codec
                .process(false, config.format, config.channels, 0, &mut out[..len]);
        }
        self.input.slots[slot] = Slot::Free;
        if self.input.stream.state() == State::Running {
            self.post_rx(slot, now)?;
            self.notify_rx();
        }
        Ok(len)
    }

    pub fn trigger(&mut self, direction: Direction, trigger: Trigger, now: u64) -> Result<(), AudioError> {
        if self.broken {
            return Err(AudioError::Device);
        }
        let queued = match direction {
            Direction::Tx => self.output.posted(),
            Direction::Rx => self.input.filled_count,
        };
        let action = self.way(direction).stream.trigger(trigger, queued)?;
        let result = self.act(direction, action, now);
        if result.is_err() {
            // The device didn't do as it was asked, and nothing it's been told can be relied on now.
            self.way(direction).stream.trigger(Trigger::Drop, 0).ok();
        }
        result
    }

    fn act(&mut self, direction: Direction, action: Action, now: u64) -> Result<(), AudioError> {
        match action {
            Action::Start => {
                self.settle(direction)?;
                if direction == Direction::Rx {
                    while let Some(slot) = self.input.free_slot() {
                        self.post_rx(slot, now)?;
                    }
                    self.notify_rx();
                }
                self.stream_command(direction, R_PCM_START)?;
                self.way(direction).started = true;
            }
            Action::Stop => {
                self.way(direction).started = false;
                self.way(direction).stop_owed = false;
                self.stream_command(direction, R_PCM_STOP)?;
                self.way(direction).stream.stopped();
                if direction == Direction::Rx {
                    // What's still posted can't be filled, so it's taken back, and what's filled kept to read.
                    self.release(direction, false)?;
                    self.prepare(direction)?;
                }
            }
            Action::Drain => {}
            Action::Discard => {
                self.release(direction, true)?;
                self.prepare(direction)?;
            }
        }
        Ok(())
    }

    /// Takes back what the device has finished with, after an interrupt. What it says about the state of
    /// either direction is in what's returned.
    pub fn service(&mut self, now: u64) -> Events {
        let cause = self.transport.take_interrupt();
        let mut events = Events {
            claimed: cause != 0,
            ..Events::default()
        };
        if self.broken {
            return events;
        }
        if self.reap(&mut events, now).is_err() {
            self.broken = true;
            events.state_changed = true;
        }
        events
    }

    fn reap(&mut self, events: &mut Events, now: u64) -> Result<(), VirtioError> {
        while let Some(used) = self.tx.poll_used(&self.memory)? {
            let slot = usize::from(self.output.by_head[usize::from(used.head)]);
            let Slot::Posted(since) = self.output.slots[slot] else {
                return Err(self.tx.break_queue());
            };
            self.output.slots[slot] = Slot::Free;
            if self.memory.load32(TX_STATUS_AT + slot * LINE) != S_OK {
                self.output.stream.device_xrun();
            }
            let left = self.output.posted();
            if self.output.stream.block_done(left, now.wrapping_sub(since)) {
                events.state_changed = true;
                self.output.stop_owed = self.output.started;
            }
            events.tx_done += 1;
        }
        while let Some(used) = self.rx.poll_used(&self.memory)? {
            let slot = usize::from(self.input.by_head[usize::from(used.head)]);
            let Slot::Posted(since) = self.input.slots[slot] else {
                return Err(self.rx.break_queue());
            };
            let len = (used.len as usize).saturating_sub(STATUS_BYTES);
            if self.memory.load32(RX_DATA_AT + slot * RX_SLOT + len) != S_OK {
                self.input.stream.device_xrun();
            }
            self.input.slots[slot] = Slot::Filled(len);
            let at = (self.input.filled_head + self.input.filled_count) % SLOTS;
            self.input.filled[at] = slot as u8;
            self.input.filled_count += 1;
            let posted = self.input.posted();
            if self.input.stream.block_done(posted, now.wrapping_sub(since)) {
                events.state_changed = true;
                self.input.stop_owed = self.input.started;
            }
            events.rx_ready += 1;
        }
        while let Some(used) = self.events.poll_used(&self.memory)? {
            let index = usize::from(self.event_by_head[usize::from(used.head)]);
            let at = EVENTS_AT + index * EVENT_BYTES;
            if self.memory.load32(at) == EVT_PCM_XRUN {
                let stream = self.memory.load32(at + 4);
                if Some(stream) == self.output.id {
                    self.output.stream.device_xrun();
                } else if Some(stream) == self.input.id {
                    self.input.stream.device_xrun();
                }
            }
            self.post_event(index)?;
        }
        Ok(())
    }

    pub fn is_broken(&self) -> bool {
        self.broken
    }
}

#[cfg(test)]
mod tests;
