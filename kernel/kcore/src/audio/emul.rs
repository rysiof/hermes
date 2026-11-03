//! An emulated sound device, for testing what's above one on every board: it plays a block each time its
//! clock ticks, keeping count and a hash of what it played, and with both directions running it captures
//! what it plays, as a loopback, or silence when there's nothing playing. It's *model*: it shows that the
//! state machine and the queues are right, and nothing about timing that a real device has.

use super::codec::{Channel, CodecError, Property, SoftCodec};
use super::{Action, AudioError, Config, Direction, Events, State, Stats, Stream, Trigger};

/// Blocks waiting, oldest first, with when each was queued or started.
struct Ring<const SLOTS: usize, const BLOCK: usize> {
    data: [[u8; BLOCK]; SLOTS],
    len: [usize; SLOTS],
    stamp: [u64; SLOTS],
    head: usize,
    count: usize,
}

impl<const SLOTS: usize, const BLOCK: usize> Ring<SLOTS, BLOCK> {
    const fn new() -> Self {
        Self {
            data: [[0; BLOCK]; SLOTS],
            len: [0; SLOTS],
            stamp: [0; SLOTS],
            head: 0,
            count: 0,
        }
    }

    fn is_full(&self) -> bool {
        self.count == SLOTS
    }

    /// Room for one more, to fill, if there is.
    fn push(&mut self, len: usize, stamp: u64) -> Option<&mut [u8]> {
        if self.is_full() {
            return None;
        }
        let at = (self.head + self.count) % SLOTS;
        self.count += 1;
        self.len[at] = len;
        self.stamp[at] = stamp;
        Some(&mut self.data[at][..len])
    }

    fn pop(&mut self) -> Option<(&[u8], u64)> {
        if self.count == 0 {
            return None;
        }
        let at = self.head;
        self.head = (self.head + 1) % SLOTS;
        self.count -= 1;
        Some((&self.data[at][..self.len[at]], self.stamp[at]))
    }

    fn clear(&mut self) {
        self.count = 0;
    }
}

/// FNV-1a, over everything played, which a test can work out for itself from what it wrote.
pub const fn fnv1a(mut hash: u32, bytes: &[u8]) -> u32 {
    let mut i = 0;
    while i < bytes.len() {
        hash ^= bytes[i] as u32;
        hash = hash.wrapping_mul(0x0100_0193);
        i += 1;
    }
    hash
}

pub const FNV_START: u32 = 0x811c_9dc5;

/// `SLOTS` blocks each way, of up to `BLOCK` bytes.
pub struct Emul<const SLOTS: usize, const BLOCK: usize> {
    tx: Stream,
    rx: Stream,
    played: Ring<SLOTS, BLOCK>,
    captured: Ring<SLOTS, BLOCK>,
    played_bytes: u64,
    played_hash: u32,
    /// When the block being captured now was started.
    capture_started: u64,
    codec: SoftCodec,
}

impl<const SLOTS: usize, const BLOCK: usize> Emul<SLOTS, BLOCK> {
    const CHECK: () = assert!(SLOTS > 0 && BLOCK > 0);

    pub const fn new() -> Self {
        let () = Self::CHECK;
        Self {
            tx: Stream::new(Direction::Tx),
            rx: Stream::new(Direction::Rx),
            played: Ring::new(),
            captured: Ring::new(),
            played_bytes: 0,
            played_hash: FNV_START,
            capture_started: 0,
            codec: SoftCodec::new(),
        }
    }

    fn stream(&mut self, direction: Direction) -> &mut Stream {
        match direction {
            Direction::Tx => &mut self.tx,
            Direction::Rx => &mut self.rx,
        }
    }

    pub fn configure(&mut self, direction: Direction, config: &Config) -> Result<(), AudioError> {
        self.stream(direction).may_configure()?;
        if config.rate != 0 {
            config.check()?;
            if config.block_size > BLOCK {
                return Err(AudioError::NotSupported);
            }
        }
        match direction {
            Direction::Tx => self.played.clear(),
            Direction::Rx => self.captured.clear(),
        }
        self.stream(direction).configured(*config);
        Ok(())
    }

    pub fn config(&self, direction: Direction) -> Option<Config> {
        match direction {
            Direction::Tx => self.tx.config(),
            Direction::Rx => self.rx.config(),
        }
    }

    pub fn state(&self, direction: Direction) -> State {
        match direction {
            Direction::Tx => self.tx.state(),
            Direction::Rx => self.rx.state(),
        }
    }

    pub fn stats(&self, direction: Direction) -> Stats {
        match direction {
            Direction::Tx => self.tx.stats(),
            Direction::Rx => self.rx.stats(),
        }
    }

    pub fn write(&mut self, block: &[u8], now: u64) -> Result<(), AudioError> {
        self.tx.may_write(block.len())?;
        let config = self.tx.config().ok_or(AudioError::InvalidState)?;
        if self.played.count >= config.depth(SLOTS) {
            return Err(AudioError::Full);
        }
        let slot = self.played.push(block.len(), now).ok_or(AudioError::Full)?;
        slot.copy_from_slice(block);
        self.codec.process(true, config.format, config.channels, 0, slot);
        let queued = self.played.count;
        self.tx.note_queued(queued);
        Ok(())
    }

    pub fn read(&mut self, out: &mut [u8], _now: u64) -> Result<usize, AudioError> {
        if let Some((block, _)) = self.captured.pop() {
            let len = block.len().min(out.len());
            out[..len].copy_from_slice(&block[..len]);
            if let Some(config) = self.rx.config() {
                self.codec
                    .process(false, config.format, config.channels, 0, &mut out[..len]);
            }
            return Ok(len);
        }
        self.rx.may_wait_to_read()?;
        Err(AudioError::Full)
    }

    pub fn trigger(&mut self, direction: Direction, trigger: Trigger, now: u64) -> Result<(), AudioError> {
        let queued = match direction {
            Direction::Tx => self.played.count,
            Direction::Rx => self.captured.count,
        };
        let action = self.stream(direction).trigger(trigger, queued)?;
        match action {
            Action::Start if direction == Direction::Rx => self.capture_started = now,
            Action::Start | Action::Drain => {}
            // Blocks go a whole one at a time, at a tick, so there's never one half done to wait for.
            Action::Stop => {
                self.stream(direction).stopped();
            }
            Action::Discard => match direction {
                Direction::Tx => self.played.clear(),
                Direction::Rx => self.captured.clear(),
            },
        }
        Ok(())
    }

    /// One block's time has gone by.
    pub fn tick(&mut self, now: u64) -> Events {
        let mut events = Events {
            claimed: true,
            ..Events::default()
        };
        let mut looped = None;
        if matches!(self.tx.state(), State::Running | State::Stopping)
            && let Some((block, stamp)) = self.played.pop()
        {
            self.played_bytes += block.len() as u64;
            self.played_hash = fnv1a(self.played_hash, block);
            looped = Some(block.len());
            let left = self.played.count;
            events.state_changed |= self.tx.block_done(left, now.wrapping_sub(stamp));
            events.tx_done += 1;
        }
        if self.rx.state() == State::Running {
            let Some(config) = self.rx.config() else {
                return events;
            };
            // What was just played, if there was some, or silence: the slot behind the head is the one
            // just popped, and still has its bytes.
            let played_at = (self.played.head + SLOTS - 1) % SLOTS;
            let len = config.block_size;
            let source = looped.map(|_| self.played.data[played_at]);
            let started = core::mem::replace(&mut self.capture_started, now);
            let room = self.captured.count < config.depth(SLOTS);
            match self.captured.push(len, started).filter(|_| room) {
                Some(slot) => {
                    match source {
                        Some(data) => {
                            let copy = len.min(data.len());
                            slot[..copy].copy_from_slice(&data[..copy]);
                            slot[copy..].fill(0);
                        }
                        None => slot.fill(0),
                    }
                    let free = config.depth(SLOTS) - self.captured.count;
                    events.state_changed |= self.rx.block_done(free, now.wrapping_sub(started));
                    events.rx_ready += 1;
                }
                None => {
                    // Can't happen while running, as a full ring is an overrun and stops it.
                    events.state_changed |= self.rx.block_done(0, 0);
                }
            }
        }
        events
    }

    pub fn set_property(&mut self, property: Property, channel: Channel) -> Result<(), CodecError> {
        self.codec.set_property(property, channel)
    }

    pub fn apply_properties(&mut self) {
        self.codec.apply_properties();
    }

    /// What's been played since the start: how many bytes, and their FNV-1a.
    pub fn played(&self) -> (u64, u32) {
        (self.played_bytes, self.played_hash)
    }

    pub fn queued(&self, direction: Direction) -> usize {
        match direction {
            Direction::Tx => self.played.count,
            Direction::Rx => self.captured.count,
        }
    }
}

impl<const SLOTS: usize, const BLOCK: usize> Default for Emul<SLOTS, BLOCK> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::super::Format;
    use super::*;

    const CONFIG: Config = Config {
        format: Format::S16,
        channels: 1,
        rate: 8000,
        block_size: 16,
        timeout_ms: 10,
        blocks: 0,
    };

    fn block(value: u8) -> [u8; 16] {
        [value; 16]
    }

    #[test]
    fn it_plays_what_it_was_given_in_order_and_says_when_it_ran_out() {
        let mut emul = Emul::<3, 16>::new();
        emul.configure(Direction::Tx, &CONFIG).unwrap();
        emul.write(&block(1), 0).unwrap();
        emul.write(&block(2), 1).unwrap();
        emul.write(&block(3), 2).unwrap();
        assert_eq!(emul.write(&block(4), 3), Err(AudioError::Full));
        emul.trigger(Direction::Tx, Trigger::Start, 3).unwrap();
        let mut hash = FNV_START;
        for (n, value) in [1, 2, 3].into_iter().enumerate() {
            let events = emul.tick(10 + n as u64);
            assert_eq!(events.tx_done, 1);
            hash = fnv1a(hash, &block(value));
        }
        assert_eq!(emul.played(), (48, hash));
        assert_eq!(emul.state(Direction::Tx), State::Error);
        let stats = emul.stats(Direction::Tx);
        assert_eq!((stats.underruns, stats.blocks, stats.most_queued), (1, 3, 3));
        // Queued at 0, 1, 2 and played at 10, 11, 12.
        assert_eq!((stats.latency_min, stats.latency_max), (10, 10));
        assert_eq!(emul.tick(20).tx_done, 0);
    }

    #[test]
    fn draining_plays_the_rest_and_ends_ready_without_an_underrun() {
        let mut emul = Emul::<4, 16>::new();
        emul.configure(Direction::Tx, &CONFIG).unwrap();
        for value in 0..3 {
            emul.write(&block(value), 0).unwrap();
        }
        emul.trigger(Direction::Tx, Trigger::Start, 0).unwrap();
        emul.tick(1);
        emul.trigger(Direction::Tx, Trigger::Drain, 1).unwrap();
        assert_eq!(emul.state(Direction::Tx), State::Stopping);
        assert_eq!(emul.write(&block(9), 1), Err(AudioError::InvalidState));
        emul.tick(2);
        assert!(emul.tick(3).state_changed);
        assert_eq!(emul.state(Direction::Tx), State::Ready);
        assert_eq!(emul.stats(Direction::Tx).underruns, 0);
        assert_eq!(emul.played().0, 48);
    }

    #[test]
    fn dropping_throws_away_what_was_queued_and_stopping_keeps_it() {
        let mut emul = Emul::<4, 16>::new();
        emul.configure(Direction::Tx, &CONFIG).unwrap();
        for value in 0..3 {
            emul.write(&block(value), 0).unwrap();
        }
        emul.trigger(Direction::Tx, Trigger::Start, 0).unwrap();
        emul.tick(1);
        emul.trigger(Direction::Tx, Trigger::Stop, 1).unwrap();
        assert_eq!(emul.state(Direction::Tx), State::Ready);
        assert_eq!(emul.tick(2).tx_done, 0);
        assert_eq!(emul.queued(Direction::Tx), 2);
        emul.trigger(Direction::Tx, Trigger::Drop, 2).unwrap();
        assert_eq!(emul.queued(Direction::Tx), 0);
        assert_eq!(emul.trigger(Direction::Tx, Trigger::Start, 2), Err(AudioError::NoBlock));
    }

    #[test]
    fn with_both_running_what_is_played_comes_back_and_otherwise_silence() {
        let mut emul = Emul::<4, 16>::new();
        emul.configure(Direction::Tx, &CONFIG).unwrap();
        emul.configure(Direction::Rx, &CONFIG).unwrap();
        emul.trigger(Direction::Rx, Trigger::Start, 0).unwrap();
        let mut out = [0xff; 16];
        assert_eq!(emul.read(&mut out, 0), Err(AudioError::Full));
        emul.tick(5);
        assert_eq!(emul.read(&mut out, 5), Ok(16));
        assert_eq!(out, [0; 16]);
        emul.write(&block(7), 5).unwrap();
        emul.write(&block(8), 5).unwrap();
        emul.trigger(Direction::Tx, Trigger::Start, 5).unwrap();
        let events = emul.tick(6);
        assert_eq!((events.tx_done, events.rx_ready), (1, 1));
        emul.tick(7);
        assert_eq!(emul.read(&mut out, 7), Ok(16));
        assert_eq!(out, block(7));
        assert_eq!(emul.read(&mut out, 7), Ok(16));
        assert_eq!(out, block(8));
        // A capture's latency is a block, from where the last one ended.
        assert_eq!(emul.stats(Direction::Rx).latency_min, 1);
    }

    #[test]
    fn a_capture_nobody_reads_overruns_and_what_it_has_can_still_be_read() {
        let mut emul = Emul::<2, 16>::new();
        emul.configure(Direction::Rx, &CONFIG).unwrap();
        emul.trigger(Direction::Rx, Trigger::Start, 0).unwrap();
        assert!(!emul.tick(1).state_changed);
        assert!(emul.tick(2).state_changed);
        assert_eq!(emul.state(Direction::Rx), State::Error);
        assert_eq!(emul.stats(Direction::Rx).overruns, 1);
        assert_eq!(emul.tick(3).rx_ready, 0);
        let mut out = [0; 16];
        assert_eq!(emul.read(&mut out, 3), Ok(16));
        assert_eq!(emul.read(&mut out, 3), Ok(16));
        assert_eq!(emul.read(&mut out, 3), Err(AudioError::InvalidState));
        emul.trigger(Direction::Rx, Trigger::Prepare, 3).unwrap();
        assert_eq!(emul.state(Direction::Rx), State::Ready);
    }

    #[test]
    fn the_configured_depth_is_as_far_ahead_as_a_writer_gets() {
        let mut emul = Emul::<4, 16>::new();
        emul.configure(Direction::Tx, &Config { blocks: 2, ..CONFIG }).unwrap();
        emul.write(&block(1), 0).unwrap();
        emul.write(&block(2), 0).unwrap();
        assert_eq!(emul.write(&block(3), 0), Err(AudioError::Full));
        // More than it has is all it has.
        emul.configure(Direction::Tx, &Config { blocks: 9, ..CONFIG }).unwrap();
        for value in 0..4 {
            emul.write(&block(value), 0).unwrap();
        }
        assert_eq!(emul.write(&block(5), 0), Err(AudioError::Full));
        // A capture two deep overruns at its second.
        emul.configure(Direction::Rx, &Config { blocks: 2, ..CONFIG }).unwrap();
        emul.trigger(Direction::Rx, Trigger::Start, 0).unwrap();
        emul.tick(1);
        assert!(emul.tick(2).state_changed);
        assert_eq!(emul.stats(Direction::Rx).overruns, 1);
    }

    #[test]
    fn what_it_can_not_hold_is_refused() {
        let mut emul = Emul::<2, 16>::new();
        assert_eq!(
            emul.configure(
                Direction::Tx,
                &Config {
                    block_size: 32,
                    ..CONFIG
                }
            ),
            Err(AudioError::NotSupported)
        );
        assert_eq!(
            emul.configure(
                Direction::Tx,
                &Config {
                    block_size: 15,
                    ..CONFIG
                }
            ),
            Err(AudioError::Invalid)
        );
        assert_eq!(emul.write(&block(1), 0), Err(AudioError::InvalidState));
    }
}
