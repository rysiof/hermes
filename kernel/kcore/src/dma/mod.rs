//! DMA with no hardware in sight, as Zephyr's `drivers/dma.h` has it: configurations, chains of blocks,
//! which channels are in use, and what a channel does next. The drivers in `hermes_drivers::dma` only
//! open registers, and `hermes::dma` has the safe way of handing a device a buffer.
//!
//! An address here is a device's, a [`DeviceAddress`]. That's not checked to be anything: a device will write
//! wherever it's told, so `hermes_drivers::dma::DmaController`, which gives one to a device, is `unsafe`
//! for that, and is therefore not here.

pub mod edu;
pub mod pdma;
pub mod pl08x;
pub mod pl330;
pub mod zdma;

/// An address as a bus master sees it. `hermes_drivers::dma::device_address` is what makes one.
pub type DeviceAddress = u64;

/// What moves where: Zephyr's `MEMORY_TO_MEMORY` and so on. A peripheral's are the ones paced by its
/// request line, on a controller that has such a thing.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Direction {
    MemoryToMemory,
    MemoryToPeripheral,
    PeripheralToMemory,
}

impl Direction {
    const fn bit(self) -> u8 {
        match self {
            Direction::MemoryToMemory => 1 << 0,
            Direction::MemoryToPeripheral => 1 << 1,
            Direction::PeripheralToMemory => 1 << 2,
        }
    }
}

/// What an address does after each unit of data: `DMA_ADDR_ADJ_*`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Adjust {
    Increment,
    Decrement,
    /// It stays where it is, as a peripheral's data register does.
    Fixed,
}

/// One stretch of a transfer, `dma_block_config`. With [`Adjust::Decrement`], an address is the first
/// data unit moved, the highest.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Block {
    pub source: DeviceAddress,
    pub dest: DeviceAddress,
    pub size: usize,
    pub source_adjust: Adjust,
    pub dest_adjust: Adjust,
}

impl Block {
    /// From memory to memory, both addresses going up.
    pub const fn new(source: DeviceAddress, dest: DeviceAddress, size: usize) -> Self {
        Self {
            source,
            dest,
            size,
            source_adjust: Adjust::Increment,
            dest_adjust: Adjust::Increment,
        }
    }

    pub const fn adjust(self, source_adjust: Adjust, dest_adjust: Adjust) -> Self {
        Self {
            source_adjust,
            dest_adjust,
            ..self
        }
    }
}

const EMPTY_BLOCK: Block = Block::new(0, 0, 0);

/// When a callback hears of progress. Errors don't depend on this.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Notify {
    /// When all of it's done.
    AtEnd,
    /// Each block too, Zephyr's `complete_callback_en`, each exactly once. Blocks then run one at a
    /// time, however the hardware could have chained them: a status bit can't count blocks if two
    /// have finished by the time anyone looks.
    EachBlock,
}

/// What a callback is told, from the controller's interrupt or a software controller's worker.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Event {
    /// A block's done and the next is starting: `DMA_STATUS_BLOCK`. Its number's from 0.
    Block(usize),
    /// All of it's done: `DMA_STATUS_COMPLETE`.
    Complete,
    /// It's over, with what got done so far undefined.
    Error(DmaError),
}

/// A function and what to tell it, `dma_callback_t`. Runs in an interrupt, so it can't wait for
/// anything. It may use the controller, including starting this channel again or stopping it.
pub type Callback = fn(arg: usize, channel: u32, event: Event);

/// A whole transfer: `dma_config`, with its chain in a slice, which is copied.
#[derive(Clone, Copy)]
pub struct Config<'a> {
    pub direction: Direction,
    /// Bytes in a data unit, each way.
    pub source_data_size: u8,
    pub dest_data_size: u8,
    /// Data units in a burst, each way.
    pub source_burst: u16,
    pub dest_burst: u16,
    pub blocks: &'a [Block],
    pub notify: Notify,
    pub callback: Option<(Callback, usize)>,
    /// Starts the first block again after the last, until stopped. Every block's then `Event::Block`.
    pub cyclic: bool,
    /// The peripheral's request line, for the directions that have one.
    pub slot: u8,
}

impl<'a> Config<'a> {
    pub const fn new(direction: Direction, blocks: &'a [Block]) -> Self {
        Self {
            direction,
            source_data_size: 1,
            dest_data_size: 1,
            source_burst: 1,
            dest_burst: 1,
            blocks,
            notify: Notify::AtEnd,
            callback: None,
            cyclic: false,
            slot: 0,
        }
    }

    pub const fn memory_to_memory(blocks: &'a [Block]) -> Self {
        Self::new(Direction::MemoryToMemory, blocks)
    }

    pub const fn data_size(self, size: u8) -> Self {
        Self {
            source_data_size: size,
            dest_data_size: size,
            ..self
        }
    }

    pub const fn burst(self, beats: u16) -> Self {
        Self {
            source_burst: beats,
            dest_burst: beats,
            ..self
        }
    }

    pub const fn notify(self, notify: Notify) -> Self {
        Self { notify, ..self }
    }

    pub const fn callback(self, callback: Callback, arg: usize) -> Self {
        Self {
            callback: Some((callback, arg)),
            ..self
        }
    }

    pub const fn cyclic(self) -> Self {
        Self { cyclic: true, ..self }
    }

    pub const fn slot(self, slot: u8) -> Self {
        Self { slot, ..self }
    }
}

/// Why a configuration isn't one a controller can do.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Invalid {
    NoBlocks,
    TooManyBlocks,
    EmptyBlock,
    BlockTooLarge,
    /// An address or a size that isn't a multiple of the data unit.
    Misaligned,
    DataSize,
    /// Different data units each way, on a controller that can't do that.
    UnequalDataSizes,
    Burst,
    UnequalBursts,
    Direction,
    /// An address going some way this controller's can't.
    Adjust,
    /// Out of what this controller can reach.
    AddressRange,
    /// A request line it doesn't have.
    Slot,
}

/// Why something didn't happen, or stopped.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DmaError {
    /// No channel's free, or none that the filter accepts.
    NoChannel,
    /// There's no channel by that number.
    BadChannel,
    /// It hasn't been requested.
    NotRequested,
    /// It's doing something, or the device is still finishing with it.
    Busy,
    /// There's nothing to start.
    NotConfigured,
    /// There's nothing to suspend or resume.
    NotRunning,
    Invalid(Invalid),
    /// That's something this hardware can't do.
    Unsupported,
    /// A buffer that a device writes shares a cache line with something else.
    SharedCacheLine,
    /// The controller says a bus access failed.
    Bus,
    /// The controller says it was told something it can't do, with its own code for what.
    Fault(u32),
    /// It's been stopped, by asking, before it finished.
    Stopped,
    /// The controller's not ready, or has stopped answering.
    Device,
}

impl From<Invalid> for DmaError {
    fn from(invalid: Invalid) -> Self {
        DmaError::Invalid(invalid)
    }
}

/// What a controller can do, `dma_get_attribute` and more.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Capabilities {
    pub channels: u32,
    /// In one configuration: what's kept for each channel, or less.
    pub max_blocks: usize,
    pub max_block_size: u64,
    /// A bit for each size in bytes that's a power of two: bit 2 means 4 bytes.
    pub data_sizes: u16,
    /// The biggest burst, of the sizes [`Capabilities::burst_is_ok`] says.
    pub max_burst: u16,
    /// As a power of two, on what's got a field for that. Otherwise anything up to the most.
    pub burst_powers_of_two: bool,
    pub directions: u8,
    pub fixed: bool,
    pub decrement: bool,
    /// Whether the two data units have to match, and the two bursts.
    pub equal_sizes: bool,
    /// Addresses have to be below this. 0 for all of them.
    pub address_limit: u64,
    /// Peripheral request lines.
    pub slots: u8,
    /// Whether the hardware can run a chain by itself, with no help from an interrupt.
    pub hardware_chain: bool,
    /// Whether it can pause a chain it's running, rather than only between blocks.
    pub suspends_chain: bool,
}

impl Capabilities {
    /// All three directions.
    pub const ALL_DIRECTIONS: u8 = 0b111;
    pub const MEMORY_TO_MEMORY: u8 = Direction::MemoryToMemory.bit();
    pub const TO_AND_FROM_PERIPHERAL: u8 = Direction::MemoryToPeripheral.bit() | Direction::PeripheralToMemory.bit();

    pub const fn supports(&self, direction: Direction) -> bool {
        self.directions & direction.bit() != 0
    }

    fn data_size_is_ok(&self, size: u8) -> bool {
        size.is_power_of_two() && self.data_sizes & 1 << size.trailing_zeros() != 0
    }

    fn burst_is_ok(&self, beats: u16) -> bool {
        beats != 0 && beats <= self.max_burst && (!self.burst_powers_of_two || beats.is_power_of_two())
    }

    fn address_is_ok(&self, address: DeviceAddress, size: usize, adjust: Adjust, unit: u8) -> bool {
        let unit = u64::from(unit);
        let size = size as u64;
        if address % unit != 0 {
            return false;
        }
        let (low, high) = match adjust {
            Adjust::Increment => (Some(address), address.checked_add(size)),
            Adjust::Fixed => (Some(address), address.checked_add(unit)),
            Adjust::Decrement => (
                address.checked_add(unit).and_then(|top| top.checked_sub(size)),
                address.checked_add(unit),
            ),
        };
        match (low, high) {
            (Some(_), Some(high)) => self.address_limit == 0 || high <= self.address_limit,
            _ => false,
        }
    }

    /// Whether this is something this controller can do at all, leaving aside how many blocks.
    pub fn check(&self, config: &Config) -> Result<(), Invalid> {
        if !self.supports(config.direction) {
            return Err(Invalid::Direction);
        }
        if config.blocks.is_empty() {
            return Err(Invalid::NoBlocks);
        }
        if config.blocks.len() > self.max_blocks {
            return Err(Invalid::TooManyBlocks);
        }
        let (source_unit, dest_unit) = (config.source_data_size, config.dest_data_size);
        if !self.data_size_is_ok(source_unit) || !self.data_size_is_ok(dest_unit) {
            return Err(Invalid::DataSize);
        }
        if self.equal_sizes && source_unit != dest_unit {
            return Err(Invalid::UnequalDataSizes);
        }
        if !self.burst_is_ok(config.source_burst) || !self.burst_is_ok(config.dest_burst) {
            return Err(Invalid::Burst);
        }
        if self.equal_sizes && config.source_burst != config.dest_burst {
            return Err(Invalid::UnequalBursts);
        }
        if config.direction != Direction::MemoryToMemory && config.slot >= self.slots {
            return Err(Invalid::Slot);
        }
        for block in config.blocks {
            if block.size == 0 {
                return Err(Invalid::EmptyBlock);
            }
            if block.size as u64 > self.max_block_size {
                return Err(Invalid::BlockTooLarge);
            }
            for adjust in [block.source_adjust, block.dest_adjust] {
                match adjust {
                    Adjust::Increment => {}
                    Adjust::Fixed if self.fixed => {}
                    Adjust::Decrement if self.decrement => {}
                    _ => return Err(Invalid::Adjust),
                }
            }
            if block.size % usize::from(source_unit) != 0 || block.size % usize::from(dest_unit) != 0 {
                return Err(Invalid::Misaligned);
            }
            if block.source % u64::from(source_unit) != 0 || block.dest % u64::from(dest_unit) != 0 {
                return Err(Invalid::Misaligned);
            }
            if !self.address_is_ok(block.source, block.size, block.source_adjust, source_unit)
                || !self.address_is_ok(block.dest, block.size, block.dest_adjust, dest_unit)
            {
                return Err(Invalid::AddressRange);
            }
        }
        Ok(())
    }
}

/// How a channel is doing, `dma_status`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Status {
    /// Whether the device may still be using memory, so whether a buffer can be touched yet.
    pub busy: bool,
    pub state: State,
    pub direction: Option<Direction>,
    /// Bytes of the configuration still to move, as well as can be known: `pending_length`. If the
    /// hardware can't say how far it's got, a block in progress counts as all still to do.
    pub pending: u64,
    /// Bytes of finished blocks since it started, `total_copied`.
    pub copied: u64,
}

/// Which channels are taken: `dma_request_channel`'s bookkeeping. Whatever holds it serializes access.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ChannelSet {
    count: u32,
    taken: u32,
}

impl ChannelSet {
    pub const fn new(count: u32) -> Self {
        assert!(count <= 32);
        Self { count, taken: 0 }
    }

    /// Takes the lowest that's free and that `filter` accepts.
    pub fn request(&mut self, filter: Option<fn(u32) -> bool>) -> Result<u32, DmaError> {
        (0..self.count)
            .find(|&channel| self.taken & 1 << channel == 0 && filter.is_none_or(|accepts| accepts(channel)))
            .inspect(|&channel| self.taken |= 1 << channel)
            .ok_or(DmaError::NoChannel)
    }

    pub fn is_taken(&self, channel: u32) -> bool {
        channel < self.count && self.taken & 1 << channel != 0
    }

    pub fn release(&mut self, channel: u32) -> Result<(), DmaError> {
        if channel >= self.count {
            return Err(DmaError::BadChannel);
        }
        if self.taken & 1 << channel == 0 {
            return Err(DmaError::NotRequested);
        }
        self.taken &= !(1 << channel);
        Ok(())
    }

    /// How many are taken.
    pub fn in_use(&self) -> u32 {
        self.taken.count_ones()
    }
}

/// Where a channel is in its life.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State {
    /// Nothing's configured.
    Idle,
    /// It could be started.
    Configured,
    Running,
    /// Asked to stop making progress. What's running might finish.
    Suspended,
    /// It finished, and can be started again.
    Done,
    /// It stopped by asking, and can be started again.
    Stopped,
    /// It stopped for this, and can be started again if that's any use.
    Failed(DmaError),
}

/// What the hardware has to do next.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Action {
    /// Nothing.
    None,
    /// This one block, with an interrupt at its end.
    Block(Block),
    /// All the blocks, by the hardware, with an interrupt at the end of the last.
    Chain,
}

/// The settings of a transfer, apart from its blocks, as hardware wants them.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Setup {
    pub direction: Direction,
    pub source_data_size: u8,
    pub dest_data_size: u8,
    pub source_burst: u16,
    pub dest_burst: u16,
    pub slot: u8,
}

/// One channel's progress through its chain: what's decided the same way for every controller,
/// whether that's a block at a time from interrupts, or a chain the hardware runs.
#[derive(Clone, Copy)]
pub struct ChannelCore<const BLOCKS: usize> {
    state: State,
    setup: Setup,
    blocks: [Block; BLOCKS],
    count: usize,
    /// The block the hardware has, or is about to be given.
    current: usize,
    /// One block at a time, rather than by the hardware.
    stepping: bool,
    notify: Notify,
    cyclic: bool,
    callback: Option<(Callback, usize)>,
    /// The block finished while suspended, and the next is for `resume` to start.
    parked: bool,
    /// Decided in an interrupt, and starts once a callback's had the chance to stop it.
    next_pending: bool,
    copied: u64,
}

impl<const BLOCKS: usize> Default for ChannelCore<BLOCKS> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const BLOCKS: usize> ChannelCore<BLOCKS> {
    pub const fn new() -> Self {
        Self {
            state: State::Idle,
            setup: Setup {
                direction: Direction::MemoryToMemory,
                source_data_size: 1,
                dest_data_size: 1,
                source_burst: 1,
                dest_burst: 1,
                slot: 0,
            },
            blocks: [EMPTY_BLOCK; BLOCKS],
            count: 0,
            current: 0,
            stepping: false,
            notify: Notify::AtEnd,
            cyclic: false,
            callback: None,
            parked: false,
            next_pending: false,
            copied: 0,
        }
    }

    pub fn state(&self) -> State {
        self.state
    }

    pub fn setup(&self) -> &Setup {
        &self.setup
    }

    pub fn blocks(&self) -> &[Block] {
        &self.blocks[..self.count]
    }

    pub fn callback(&self) -> Option<(Callback, usize)> {
        self.callback
    }

    fn is_active(&self) -> bool {
        matches!(self.state, State::Running | State::Suspended)
    }

    /// Whether the whole chain is the hardware's.
    pub fn is_chained(&self) -> bool {
        !self.stepping
    }

    /// Takes a new configuration, if it's valid and the channel isn't running. Nothing changes if not.
    pub fn configure(&mut self, config: &Config, capabilities: &Capabilities) -> Result<(), DmaError> {
        if self.is_active() {
            return Err(DmaError::Busy);
        }
        capabilities.check(config)?;
        if config.blocks.len() > BLOCKS {
            return Err(Invalid::TooManyBlocks.into());
        }
        self.blocks[..config.blocks.len()].copy_from_slice(config.blocks);
        self.count = config.blocks.len();
        self.setup = Setup {
            direction: config.direction,
            source_data_size: config.source_data_size,
            dest_data_size: config.dest_data_size,
            source_burst: config.source_burst,
            dest_burst: config.dest_burst,
            slot: config.slot,
        };
        self.notify = config.notify;
        self.cyclic = config.cyclic;
        self.callback = config.callback;
        self.stepping =
            self.count == 1 || !capabilities.hardware_chain || config.notify == Notify::EachBlock || config.cyclic;
        self.state = State::Configured;
        self.current = 0;
        self.copied = 0;
        self.parked = false;
        self.next_pending = false;
        Ok(())
    }

    /// What to give the hardware to start from the beginning. Asking while it's running is `Busy`.
    pub fn start(&mut self) -> Result<Action, DmaError> {
        match self.state {
            State::Idle => return Err(DmaError::NotConfigured),
            State::Running | State::Suspended => return Err(DmaError::Busy),
            State::Configured | State::Done | State::Stopped | State::Failed(_) => {}
        }
        self.state = State::Running;
        self.current = 0;
        self.copied = 0;
        self.parked = false;
        self.next_pending = false;
        Ok(if self.stepping {
            Action::Block(self.blocks[0])
        } else {
            Action::Chain
        })
    }

    /// The hardware wouldn't take what `start` said. It hasn't started, and this says so.
    pub fn start_failed(&mut self, error: DmaError) {
        self.state = State::Failed(error);
    }

    /// Whatever's happening, it isn't to carry on. True if it was, and the hardware has to be told.
    pub fn stop(&mut self) -> bool {
        let was_active = self.is_active();
        if was_active {
            self.state = State::Stopped;
        }
        self.parked = false;
        self.next_pending = false;
        was_active
    }

    /// True if the hardware has to be told as well, as it's running a chain that nothing else can pause.
    pub fn suspend(&mut self) -> Result<bool, DmaError> {
        match self.state {
            State::Running => {
                self.state = State::Suspended;
                Ok(!self.stepping)
            }
            State::Suspended => Ok(false),
            _ => Err(DmaError::NotRunning),
        }
    }

    /// What to carry on with. A chain the hardware's holding gets `Chain`, and it's told to carry on.
    pub fn resume(&mut self) -> Result<Action, DmaError> {
        match self.state {
            State::Suspended => {
                self.state = State::Running;
                if !self.stepping {
                    return Ok(Action::Chain);
                }
                if self.parked {
                    self.parked = false;
                    return Ok(Action::Block(self.blocks[self.current]));
                }
                Ok(Action::None)
            }
            State::Running => Ok(Action::None),
            _ => Err(DmaError::NotRunning),
        }
    }

    /// One block, as it says, keeping everything else: `dma_reload`.
    pub fn reload(
        &mut self,
        source: DeviceAddress,
        dest: DeviceAddress,
        size: usize,
        capabilities: &Capabilities,
    ) -> Result<(), DmaError> {
        if self.is_active() {
            return Err(DmaError::Busy);
        }
        if self.state == State::Idle {
            return Err(DmaError::NotConfigured);
        }
        let block = Block {
            source,
            dest,
            size,
            ..self.blocks[0]
        };
        let config = Config {
            direction: self.setup.direction,
            source_data_size: self.setup.source_data_size,
            dest_data_size: self.setup.dest_data_size,
            source_burst: self.setup.source_burst,
            dest_burst: self.setup.dest_burst,
            blocks: &[block],
            notify: self.notify,
            callback: self.callback,
            cyclic: self.cyclic,
            slot: self.setup.slot,
        };
        capabilities.check(&config)?;
        self.blocks[0] = block;
        self.count = 1;
        self.stepping = true;
        self.state = State::Configured;
        self.current = 0;
        self.copied = 0;
        Ok(())
    }

    /// The hardware says what it was given is done. Returns what a callback is to hear, if anything,
    /// and [`ChannelCore::take_next`] then says what to give the hardware, once that's been told.
    /// If it's stale, from before a stop, that's nothing.
    pub fn on_done(&mut self) -> Option<Event> {
        if !self.is_active() {
            return None;
        }
        if !self.stepping {
            self.copied = self.blocks().iter().map(|block| block.size as u64).sum();
            self.state = State::Done;
            return Some(Event::Complete);
        }
        self.copied += self.blocks[self.current].size as u64;
        let finished = self.current;
        let last = finished + 1 == self.count;
        if last && !self.cyclic {
            self.state = State::Done;
            return Some(Event::Complete);
        }
        self.current = if last { 0 } else { finished + 1 };
        if self.state == State::Suspended {
            self.parked = true;
        } else {
            self.next_pending = true;
        }
        (self.notify == Notify::EachBlock || self.cyclic).then_some(Event::Block(finished))
    }

    /// The next block, if it's still to run, now that a callback's had its chance to say otherwise.
    pub fn take_next(&mut self) -> Action {
        if !self.next_pending {
            return Action::None;
        }
        self.next_pending = false;
        if self.state == State::Suspended {
            self.parked = true;
            return Action::None;
        }
        if self.state == State::Running {
            Action::Block(self.blocks[self.current])
        } else {
            Action::None
        }
    }

    /// The hardware says it went wrong. What a callback is to hear, if it's not stale.
    pub fn on_error(&mut self, error: DmaError) -> Option<Event> {
        if !self.is_active() {
            return None;
        }
        self.state = State::Failed(error);
        self.parked = false;
        self.next_pending = false;
        Some(Event::Error(error))
    }

    /// Bytes still to move, given how much of the block in progress the hardware says is left, if it can.
    pub fn pending(&self, left_in_block: Option<u64>) -> u64 {
        let all = |blocks: &[Block]| blocks.iter().map(|block| block.size as u64).sum::<u64>();
        match self.state {
            State::Idle | State::Done => 0,
            State::Configured => all(self.blocks()),
            _ if !self.stepping => left_in_block.unwrap_or_else(|| all(self.blocks())),
            _ => {
                let here = self.blocks[self.current].size as u64;
                left_in_block.map_or(here, |left| left.min(here)) + all(&self.blocks[self.current + 1..self.count])
            }
        }
    }

    pub fn copied(&self) -> u64 {
        self.copied
    }

    pub fn status(&self, busy: bool, left_in_block: Option<u64>) -> Status {
        Status {
            busy,
            state: self.state,
            direction: (self.state != State::Idle).then_some(self.setup.direction),
            pending: self.pending(left_in_block),
            copied: self.copied,
        }
    }

    /// Back to as new.
    pub fn clear(&mut self) {
        *self = Self::new();
    }
}

/// Makes blocks out of two lists of pieces of memory that needn't line up: each block goes as far as
/// the piece on either side lets it. Both have to add up to the same.
pub fn blocks_from_segments(
    sources: &[(DeviceAddress, usize)],
    dests: &[(DeviceAddress, usize)],
    out: &mut [Block],
) -> Result<usize, Invalid> {
    let total = |list: &[(DeviceAddress, usize)]| list.iter().map(|segment| segment.1).sum::<usize>();
    if total(sources) != total(dests) {
        return Err(Invalid::BlockTooLarge);
    }
    let (mut source_index, mut dest_index) = (0, 0);
    let (mut source_done, mut dest_done) = (0, 0);
    let mut count = 0;
    while source_index < sources.len() && dest_index < dests.len() {
        let (source, source_size) = sources[source_index];
        let (dest, dest_size) = dests[dest_index];
        let size = (source_size - source_done).min(dest_size - dest_done);
        if size != 0 {
            let slot = out.get_mut(count).ok_or(Invalid::TooManyBlocks)?;
            *slot = Block::new(source + source_done as u64, dest + dest_done as u64, size);
            count += 1;
        }
        source_done += size;
        dest_done += size;
        if source_done == source_size {
            source_index += 1;
            source_done = 0;
        }
        if dest_done == dest_size {
            dest_index += 1;
            dest_done = 0;
        }
    }
    if count == 0 {
        return Err(Invalid::NoBlocks);
    }
    Ok(count)
}

#[cfg(test)]
mod tests;
