//! Audio streams, as Zephyr's I2S class has them: configure a direction, queue blocks of samples, and trigger
//! it, with the same states and the same rules for what each trigger does in each of them.
//!
//! | Trigger | From | To | What happens to what's queued |
//! |---|---|---|---|
//! | `Start` | Ready, with a block queued to send | Running | Sent, or filled, one after another |
//! | `Stop` | Running | Stopping, then Ready | Kept: sending stops after what the device has, and the rest waits for the next start |
//! | `Drain` | Running | Stopping, then Ready | Sent, all of it, before stopping |
//! | `Drop` | Anything but NotReady | Ready | Thrown away, at once |
//! | `Prepare` | Error | Ready | Thrown away |
//!
//! Running out of blocks to send while running is an underrun, and a received block with nowhere to go is
//! an overrun: either puts the stream in Error, counted, until `Prepare` or `Drop`. Configuring is only for
//! NotReady and Ready, and a rate of 0 takes it back to NotReady. Zephyr hands blocks over from a memory slab;
//! here a block is copied into one of the device's own slots, which is that slab, as everything here goes
//! through memory a device can see anyway.
//!
//! [`Stream`] is that state machine, for a driver to keep one of per direction. [`I2s`] is what a driver
//! offers, never waiting: a block with nowhere to go is `Full`, and the kernel does the waiting, woken by
//! what [`I2s::service`] says happened.

pub mod codec;
pub mod emul;

/// Which way samples go.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Direction {
    /// To the device, to be played.
    Tx,
    /// From the device, captured.
    Rx,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Format {
    /// Signed 16 bits, little-endian.
    S16,
    /// Signed 32 bits, little-endian.
    S32,
}

impl Format {
    pub const fn bytes(self) -> usize {
        match self {
            Self::S16 => 2,
            Self::S32 => 4,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Config {
    pub format: Format,
    pub channels: u8,
    /// Frames a second, Zephyr's `frame_clk_freq`. 0 takes the direction back to NotReady.
    pub rate: u32,
    /// Bytes in each block, a whole number of frames. For low latency, a device's period.
    pub block_size: usize,
    /// How long a write or read waits for room or for data, in milliseconds.
    pub timeout_ms: u32,
    /// The most blocks queued at once, which Zephyr has as the size of the memory slab given: how far ahead
    /// a writer can get, and so the latency. At most the device's slots, and 0 for all of them.
    pub blocks: u8,
}

impl Config {
    pub const fn frame_bytes(&self) -> usize {
        self.format.bytes() * self.channels as usize
    }

    /// How long a block lasts, in microseconds, rounded down.
    pub const fn block_us(&self) -> u64 {
        if self.rate == 0 || self.channels == 0 {
            return 0;
        }
        (self.block_size / self.frame_bytes()) as u64 * 1_000_000 / self.rate as u64
    }

    /// How many blocks can be queued, for a device with this many slots.
    pub fn depth(&self, slots: usize) -> usize {
        if self.blocks == 0 {
            slots
        } else {
            usize::from(self.blocks).min(slots)
        }
    }

    /// What every device asks of a configuration, before what it can do itself.
    pub fn check(&self) -> Result<(), AudioError> {
        if self.channels == 0 || self.block_size == 0 || !self.block_size.is_multiple_of(self.frame_bytes()) {
            return Err(AudioError::Invalid);
        }
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Trigger {
    Start,
    Stop,
    Drain,
    Drop,
    Prepare,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State {
    NotReady,
    Ready,
    Running,
    Stopping,
    Error,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum AudioError {
    /// Not in a state that allows it: Zephyr's `-EIO`.
    InvalidState,
    /// A configuration or block that makes no sense: `-EINVAL`.
    Invalid,
    /// Something the device can't do: `-ENOTSUP`.
    NotSupported,
    /// Nothing queued to start sending: `-ENOMEM`, as Zephyr's drivers say for it.
    NoBlock,
    /// No room for a block, or none to take, just now. The kernel waits on this, and turns it into
    /// `Timeout` when it's waited long enough.
    Full,
    /// Waited as long as the configuration said: `-EAGAIN`.
    Timeout,
    /// The device failed, or isn't there.
    Device,
    /// Someone else is using it: `-EBUSY`.
    Busy,
}

impl AudioError {
    pub const fn errno(self) -> i32 {
        match self {
            Self::InvalidState | Self::Device => -5,
            Self::Invalid => -22,
            Self::NotSupported => -134,
            Self::NoBlock => -12,
            Self::Full | Self::Timeout => -11,
            Self::Busy => -16,
        }
    }
}

/// What's happened to a direction since it was configured.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Stats {
    /// Blocks the device finished with: sent, or filled.
    pub blocks: u32,
    pub underruns: u32,
    pub overruns: u32,
    /// What the device itself reported as an underrun or overrun, where it can.
    pub device_xruns: u32,
    /// From a block being queued to the device being done with it, for sending, or from a block being
    /// given to the device to it coming back full. In the time base's units, which the kernel's are cycles.
    pub latency_min: u64,
    pub latency_max: u64,
    pub latency_total: u64,
    /// Of the most blocks queued at once, for seeing how far ahead a writer keeps.
    pub most_queued: u32,
}

impl Stats {
    pub fn record_latency(&mut self, latency: u64) {
        if self.blocks == 0 || latency < self.latency_min {
            self.latency_min = latency;
        }
        self.latency_max = self.latency_max.max(latency);
        self.latency_total = self.latency_total.saturating_add(latency);
        self.blocks += 1;
    }

    pub fn latency_mean(&self) -> u64 {
        if self.blocks == 0 {
            0
        } else {
            self.latency_total / u64::from(self.blocks)
        }
    }
}

/// What a driver tells the kernel it's done, from an interrupt or its clock, so that whoever is waiting
/// for room or for data can look again.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Events {
    /// Slots freed for sending.
    pub tx_done: u32,
    /// Blocks received.
    pub rx_ready: u32,
    /// Either direction changed state by itself: finished stopping, or went into Error.
    pub state_changed: bool,
    /// The interrupt was this device's.
    pub claimed: bool,
}

impl Events {
    pub fn merge(&mut self, other: Events) {
        self.tx_done += other.tx_done;
        self.rx_ready += other.rx_ready;
        self.state_changed |= other.state_changed;
        self.claimed |= other.claimed;
    }
}

/// What a driver has to do about a trigger the state machine has allowed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Action {
    /// Start the device on what's queued.
    Start,
    /// Stop the device, keeping what's queued.
    Stop,
    /// Nothing to do yet: let what's queued finish, and the stream stops when it's gone.
    Drain,
    /// Stop the device and throw away what's queued.
    Discard,
}

/// One direction's state, by Zephyr's rules.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Stream {
    direction: Direction,
    state: State,
    config: Option<Config>,
    stats: Stats,
}

impl Stream {
    pub const fn new(direction: Direction) -> Self {
        Self {
            direction,
            state: State::NotReady,
            config: None,
            stats: Stats {
                blocks: 0,
                underruns: 0,
                overruns: 0,
                device_xruns: 0,
                latency_min: 0,
                latency_max: 0,
                latency_total: 0,
                most_queued: 0,
            },
        }
    }

    pub fn state(&self) -> State {
        self.state
    }

    pub fn config(&self) -> Option<Config> {
        self.config
    }

    pub fn stats(&self) -> Stats {
        self.stats
    }

    pub fn stats_mut(&mut self) -> &mut Stats {
        &mut self.stats
    }

    /// Whether a configuration may be given now. A driver checks it against what it can do, and then
    /// calls `configured`.
    pub fn may_configure(&self) -> Result<(), AudioError> {
        match self.state {
            State::NotReady | State::Ready => Ok(()),
            _ => Err(AudioError::InvalidState),
        }
    }

    /// The device has the configuration, or with a rate of 0, has let go of it.
    pub fn configured(&mut self, config: Config) {
        if config.rate == 0 {
            self.state = State::NotReady;
            self.config = None;
        } else {
            self.state = State::Ready;
            self.config = Some(config);
            self.stats = Stats::default();
        }
    }

    /// Whether a block may be queued to send, and is the right size.
    pub fn may_write(&self, length: usize) -> Result<(), AudioError> {
        if self.direction != Direction::Tx || !matches!(self.state, State::Ready | State::Running) {
            return Err(AudioError::InvalidState);
        }
        match self.config {
            Some(config)
                if length <= config.block_size && length.is_multiple_of(config.frame_bytes()) && length > 0 =>
            {
                Ok(())
            }
            _ => Err(AudioError::Invalid),
        }
    }

    /// Whether a reader with none to take should wait for one, rather than being told there'll be none.
    pub fn may_wait_to_read(&self) -> Result<(), AudioError> {
        match self.state {
            State::Ready | State::Running | State::Stopping if self.direction == Direction::Rx => Ok(()),
            _ => Err(AudioError::InvalidState),
        }
    }

    /// A trigger, with `queued` blocks waiting to send or to be read. What the driver has to do, if it's allowed.
    pub fn trigger(&mut self, trigger: Trigger, queued: usize) -> Result<Action, AudioError> {
        let (next, action) = match (trigger, self.state) {
            (Trigger::Start, State::Ready) => {
                if self.direction == Direction::Tx && queued == 0 {
                    return Err(AudioError::NoBlock);
                }
                (State::Running, Action::Start)
            }
            (Trigger::Stop, State::Running) => (State::Stopping, Action::Stop),
            // Received blocks are only ever whole, so draining what's coming in is stopping.
            (Trigger::Drain, State::Running) if self.direction == Direction::Rx => (State::Stopping, Action::Stop),
            (Trigger::Drain, State::Running) => (State::Stopping, Action::Drain),
            (Trigger::Drop, State::NotReady) => return Err(AudioError::InvalidState),
            (Trigger::Drop, _) => (State::Ready, Action::Discard),
            (Trigger::Prepare, State::Error) => (State::Ready, Action::Discard),
            _ => return Err(AudioError::InvalidState),
        };
        self.state = next;
        Ok(action)
    }

    /// The device has stopped as it was told to, for a driver that has to wait for it to.
    pub fn stopped(&mut self) -> bool {
        if self.state == State::Stopping {
            self.state = State::Ready;
            return true;
        }
        false
    }

    /// The device is done with a block: sent, or filled. `queued` is how many are left to send, or how
    /// many slots are left to fill, and `latency` how long it took. Returns whether the state changed.
    pub fn block_done(&mut self, queued: usize, latency: u64) -> bool {
        self.stats.record_latency(latency);
        match (self.direction, self.state) {
            (Direction::Tx, State::Running) if queued == 0 => {
                self.stats.underruns += 1;
                self.state = State::Error;
                true
            }
            (Direction::Tx, State::Stopping) if queued == 0 => {
                self.state = State::Ready;
                true
            }
            (Direction::Rx, State::Running) if queued == 0 => {
                // Nowhere for the next one to go.
                self.stats.overruns += 1;
                self.state = State::Error;
                true
            }
            _ => false,
        }
    }

    /// For a device that says for itself that it ran out, or over.
    pub fn device_xrun(&mut self) {
        self.stats.device_xruns += 1;
    }

    pub fn note_queued(&mut self, queued: usize) {
        self.stats.most_queued = self.stats.most_queued.max(queued as u32);
    }
}

/// A sound device, as a driver offers it. Everything takes `&self`, as an interrupt shares it with a
/// thread, and nothing waits.
pub trait I2s: Sync {
    fn configure(&self, direction: Direction, config: &Config) -> Result<(), AudioError>;
    fn config(&self, direction: Direction) -> Option<Config>;
    fn state(&self, direction: Direction) -> State;
    /// Copies a block in to be sent, stamped with the time now. `Full` if every slot's in use.
    fn write(&self, block: &[u8], now: u64) -> Result<(), AudioError>;
    /// Copies out the oldest block received, with how long it is, or `Full` if there's none yet.
    fn read(&self, out: &mut [u8], now: u64) -> Result<usize, AudioError>;
    fn trigger(&self, direction: Direction, trigger: Trigger, now: u64) -> Result<(), AudioError>;
    /// What the device has done since last asked. Called from its interrupt, and by the kernel's clock for
    /// one that has none.
    fn service(&self, now: u64) -> Events;
    fn stats(&self, direction: Direction) -> Stats;
    /// How many blocks can be queued at once, each way.
    fn slots(&self) -> usize;
    /// The interrupt to connect, as a line and its priority, or `None` for a device the kernel has to
    /// drive by its clock, every `block_us` of the configuration.
    fn interrupt(&self) -> Option<(u32, u8)>;
    /// Zephyr's codec properties, which take effect together at `apply_properties`.
    fn set_property(&self, property: codec::Property, channel: codec::Channel) -> Result<(), codec::CodecError>;
    fn apply_properties(&self);
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONFIG: Config = Config {
        format: Format::S16,
        channels: 2,
        rate: 48_000,
        block_size: 192,
        timeout_ms: 100,
        blocks: 0,
    };

    fn ready(direction: Direction) -> Stream {
        let mut stream = Stream::new(direction);
        stream.may_configure().unwrap();
        stream.configured(CONFIG);
        stream
    }

    #[test]
    fn configuring_is_for_not_ready_and_ready_only_and_a_rate_of_zero_goes_back() {
        let mut stream = ready(Direction::Tx);
        assert_eq!(stream.state(), State::Ready);
        assert_eq!(stream.trigger(Trigger::Start, 1), Ok(Action::Start));
        assert_eq!(stream.may_configure(), Err(AudioError::InvalidState));
        stream.trigger(Trigger::Drop, 1).unwrap();
        stream.configured(Config { rate: 0, ..CONFIG });
        assert_eq!(stream.state(), State::NotReady);
        assert_eq!(stream.config(), None);
        assert_eq!(stream.may_write(4), Err(AudioError::InvalidState));
    }

    #[test]
    fn sending_starts_only_with_something_to_send() {
        let mut stream = ready(Direction::Tx);
        assert_eq!(stream.trigger(Trigger::Start, 0), Err(AudioError::NoBlock));
        assert_eq!(stream.state(), State::Ready);
        // Receiving has nothing to wait for.
        let mut rx = ready(Direction::Rx);
        assert_eq!(rx.trigger(Trigger::Start, 0), Ok(Action::Start));
    }

    #[test]
    fn each_trigger_is_refused_where_zephyr_refuses_it() {
        use State::*;
        use Trigger::*;
        // (from, trigger, allowed), for sending with a block queued.
        let table = [
            (NotReady, Start, false),
            (NotReady, Drop, false),
            (NotReady, Prepare, false),
            (Ready, Stop, false),
            (Ready, Drain, false),
            (Ready, Prepare, false),
            (Ready, Drop, true),
            (Running, Start, false),
            (Running, Prepare, false),
            (Running, Stop, true),
            (Running, Drain, true),
            (Running, Drop, true),
            (Stopping, Start, false),
            (Stopping, Stop, false),
            (Stopping, Drop, true),
            (Error, Start, false),
            (Error, Stop, false),
            (Error, Drain, false),
            (Error, Prepare, true),
            (Error, Drop, true),
        ];
        for (from, trigger, allowed) in table {
            let mut stream = Stream {
                state: from,
                ..ready(Direction::Tx)
            };
            assert_eq!(stream.trigger(trigger, 1).is_ok(), allowed, "{trigger:?} in {from:?}");
            if !allowed {
                assert_eq!(stream.state(), from, "a refused trigger changes nothing");
            }
        }
    }

    #[test]
    fn running_out_while_running_is_an_underrun_but_while_draining_is_the_end() {
        let mut stream = ready(Direction::Tx);
        stream.trigger(Trigger::Start, 2).unwrap();
        assert!(!stream.block_done(1, 10));
        assert!(stream.block_done(0, 20));
        assert_eq!(stream.state(), State::Error);
        assert_eq!(stream.stats().underruns, 1);
        assert_eq!(stream.may_write(4), Err(AudioError::InvalidState));
        assert_eq!(stream.trigger(Trigger::Prepare, 0), Ok(Action::Discard));
        assert_eq!(stream.state(), State::Ready);

        stream.trigger(Trigger::Start, 2).unwrap();
        assert_eq!(stream.trigger(Trigger::Drain, 2), Ok(Action::Drain));
        assert!(!stream.block_done(1, 10));
        assert!(stream.block_done(0, 10));
        assert_eq!(stream.state(), State::Ready);
        assert_eq!(stream.stats().underruns, 1);
        assert_eq!(stream.stats().blocks, 4);
    }

    #[test]
    fn a_received_block_with_nowhere_to_go_next_is_an_overrun() {
        let mut stream = ready(Direction::Rx);
        stream.trigger(Trigger::Start, 0).unwrap();
        assert!(!stream.block_done(2, 5));
        assert!(stream.block_done(0, 5));
        assert_eq!(stream.state(), State::Error);
        assert_eq!(stream.stats().overruns, 1);
        // What was received can still be read, but there's nothing more to wait for.
        assert_eq!(stream.may_wait_to_read(), Err(AudioError::InvalidState));
        // Draining a capture is stopping it.
        let mut stream = ready(Direction::Rx);
        stream.trigger(Trigger::Start, 0).unwrap();
        assert_eq!(stream.trigger(Trigger::Drain, 0), Ok(Action::Stop));
        assert!(stream.stopped());
        assert_eq!(stream.state(), State::Ready);
    }

    #[test]
    fn a_block_must_fit_and_be_whole_frames() {
        let stream = ready(Direction::Tx);
        assert_eq!(stream.may_write(192), Ok(()));
        assert_eq!(stream.may_write(4), Ok(()));
        assert_eq!(stream.may_write(196), Err(AudioError::Invalid));
        assert_eq!(stream.may_write(6), Err(AudioError::Invalid));
        assert_eq!(stream.may_write(0), Err(AudioError::Invalid));
        assert_eq!(ready(Direction::Rx).may_write(4), Err(AudioError::InvalidState));
    }

    #[test]
    fn latency_is_kept_as_least_most_and_mean() {
        let mut stats = Stats::default();
        for latency in [30, 10, 20] {
            stats.record_latency(latency);
        }
        assert_eq!(
            (stats.latency_min, stats.latency_max, stats.latency_mean()),
            (10, 30, 20)
        );
        assert_eq!(CONFIG.block_us(), 1000);
        assert_eq!(
            Config {
                block_size: 6,
                ..CONFIG
            }
            .check(),
            Err(AudioError::Invalid)
        );
    }
}
