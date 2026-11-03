//! LIN, as ISO 17987 and LIN 2.2A have it: a master that runs a schedule table of frame slots, sending each
//! header (a break, the sync byte 0x55, a protected identifier), and slaves that answer the headers they
//! publish and take in those they subscribe to, with classic and enhanced checksums.
//!
//! Over a `LinUart`, which is a UART on a single wire that hears what it sends, and can send and detect a
//! break. These are machines with time passed in, and nothing here has been on a LIN bus: there's no
//! emulator of one, so they're tested against a model of the wire.

/// The sync byte that follows a break.
pub const SYNC: u8 = 0x55;
/// The diagnostic frames, which always have the classic checksum.
pub const MASTER_REQUEST: u8 = 0x3c;
pub const SLAVE_RESPONSE: u8 = 0x3d;

/// An identifier of 6 bits with its two parity bits, as it goes on the wire.
pub const fn protected_id(id: u8) -> u8 {
    let p0 = (id ^ id >> 1 ^ id >> 2 ^ id >> 4) & 1;
    let p1 = !(id >> 1 ^ id >> 3 ^ id >> 4 ^ id >> 5) & 1;
    id & 0x3f | p0 << 6 | p1 << 7
}

/// The identifier in a protected one, if its parity's right.
pub const fn identifier(protected: u8) -> Option<u8> {
    let id = protected & 0x3f;
    if protected_id(id) == protected { Some(id) } else { None }
}

/// The sum with carries added back in, inverted, as both checksums are.
fn sum(start: u8, data: &[u8]) -> u8 {
    let total = data.iter().fold(u16::from(start), |sum, byte| {
        let sum = sum + u16::from(*byte);
        if sum > 0xff { sum - 0xff } else { sum }
    });
    !(total as u8)
}

/// LIN 1.x's, of the data alone.
pub fn classic_checksum(data: &[u8]) -> u8 {
    sum(0, data)
}

/// LIN 2.x's, of the protected identifier and the data.
pub fn enhanced_checksum(protected: u8, data: &[u8]) -> u8 {
    sum(protected, data)
}

/// Which checksum a frame has.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Checksum {
    Classic,
    Enhanced,
}

impl Checksum {
    /// The one a frame has: diagnostic frames' is always classic.
    pub const fn for_frame(self, id: u8) -> Self {
        if id == MASTER_REQUEST || id == SLAVE_RESPONSE {
            Self::Classic
        } else {
            self
        }
    }

    pub fn of(self, id: u8, data: &[u8]) -> u8 {
        match self.for_frame(id) {
            Self::Classic => classic_checksum(data),
            Self::Enhanced => enhanced_checksum(protected_id(id), data),
        }
    }
}

/// What a UART on the wire reads.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Event {
    Byte(u8),
    /// At least 11 bits of dominant, which is what a LIN UART detects a break by, or a zero with a
    /// framing error, which is how a plain one sees it.
    Break,
}

/// A UART on a single LIN wire, which hears back all it sends.
pub trait LinUart {
    /// At least 13 bits' time of dominant, then the delimiter.
    fn send_break(&mut self);
    fn write(&mut self, byte: u8);
    fn read(&mut self) -> Option<Event>;
}

/// The longest a frame of this many bytes can take at this rate, in microseconds: 1.4 times its nominal
/// bits, as the specification allows, of a header of 34 and 10 a byte with the checksum.
pub const fn frame_time_max_us(len: u8, baud: u32) -> u32 {
    let bits = 34 + 10 * (len as u32 + 1);
    bits * 14 * 100_000 / baud
}

/// Who sends a frame's response.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Publisher {
    Master,
    Slave,
}

/// One slot of a schedule table.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Slot {
    pub id: u8,
    pub len: u8,
    pub publisher: Publisher,
    /// How long until the next slot's header, in milliseconds.
    pub delay_ms: u32,
}

/// What the master saw in a slot.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MasterEvent {
    /// A whole response with the right checksum: the slot's frame, which `Master::data` holds.
    Frame {
        id: u8,
        len: u8,
    },
    /// Nobody answered.
    NoResponse {
        id: u8,
    },
    /// Some, but not all.
    Incomplete {
        id: u8,
        got: u8,
    },
    Checksum {
        id: u8,
    },
    /// What came back of what it sent itself wasn't what it sent: something else is driving the wire.
    BitError {
        id: u8,
    },
}

/// Why a schedule can't be run.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ScheduleError {
    /// A slot too short for its frame at this rate.
    SlotTooShort(usize),
    /// An identifier past 6 bits, or a length past 8.
    BadSlot(usize),
    Empty,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Phase {
    /// Before the first header, or between slots.
    Waiting,
    /// A header's been sent; what comes back is being collected.
    Collecting,
}

/// The master of a LIN cluster, running a schedule table over and over.
pub struct Master<'a> {
    table: &'a [Slot],
    checksum: Checksum,
    index: usize,
    phase: Phase,
    slot_started: u64,
    /// The header and response as heard back, after the break.
    heard: [u8; 11],
    heard_length: usize,
    broke: bool,
    data: [u8; 8],
}

impl<'a> Master<'a> {
    /// A master for this table at this rate, with this checksum for its frames.
    pub fn new(table: &'a [Slot], baud: u32, checksum: Checksum) -> Result<Self, ScheduleError> {
        if table.is_empty() {
            return Err(ScheduleError::Empty);
        }
        for (index, slot) in table.iter().enumerate() {
            if slot.id > 0x3f || slot.len == 0 || slot.len > 8 {
                return Err(ScheduleError::BadSlot(index));
            }
            if slot.delay_ms * 1000 < frame_time_max_us(slot.len, baud) {
                return Err(ScheduleError::SlotTooShort(index));
            }
        }
        Ok(Self {
            table,
            checksum,
            index: 0,
            phase: Phase::Waiting,
            slot_started: 0,
            heard: [0; 11],
            heard_length: 0,
            broke: false,
            data: [0; 8],
        })
    }

    /// The last frame's data, of the length its event said.
    pub fn data(&self) -> &[u8] {
        &self.data
    }

    /// The slot that's next, or going.
    pub const fn slot(&self) -> usize {
        self.index
    }

    /// What's due: a header at the start of each slot, and what came back judged at its end. `publish` is
    /// asked for the master's own data for a slot it publishes, into a buffer of the slot's length.
    pub fn poll(
        &mut self,
        now: u64,
        uart: &mut dyn LinUart,
        publish: &mut dyn FnMut(u8, &mut [u8]),
    ) -> Option<MasterEvent> {
        while let Some(event) = uart.read() {
            match event {
                Event::Break => {
                    self.broke = true;
                    self.heard_length = 0;
                }
                Event::Byte(byte) if self.broke && self.heard_length < self.heard.len() => {
                    self.heard[self.heard_length] = byte;
                    self.heard_length += 1;
                }
                Event::Byte(_) => {}
            }
        }
        let slot = self.table[self.index];
        match self.phase {
            Phase::Waiting => {
                self.start(now, uart, slot, publish);
                None
            }
            Phase::Collecting if now >= self.slot_started + u64::from(slot.delay_ms) => {
                let event = self.judge(slot);
                self.index = (self.index + 1) % self.table.len();
                let next = self.table[self.index];
                self.start(now, uart, next, publish);
                Some(event)
            }
            Phase::Collecting => None,
        }
    }

    fn start(&mut self, now: u64, uart: &mut dyn LinUart, slot: Slot, publish: &mut dyn FnMut(u8, &mut [u8])) {
        self.phase = Phase::Collecting;
        self.slot_started = now;
        self.heard_length = 0;
        self.broke = false;
        uart.send_break();
        uart.write(SYNC);
        uart.write(protected_id(slot.id));
        if slot.publisher == Publisher::Master {
            let len = usize::from(slot.len);
            let mut data = [0; 8];
            publish(slot.id, &mut data[..len]);
            for byte in &data[..len] {
                uart.write(*byte);
            }
            uart.write(self.checksum.of(slot.id, &data[..len]));
        }
    }

    fn judge(&mut self, slot: Slot) -> MasterEvent {
        let id = slot.id;
        let len = usize::from(slot.len);
        let heard = &self.heard[..self.heard_length];
        if !self.broke || heard.len() < 2 || heard[0] != SYNC || heard[1] != protected_id(id) {
            return MasterEvent::BitError { id };
        }
        let response = &heard[2..];
        if response.is_empty() {
            return MasterEvent::NoResponse { id };
        }
        if response.len() < len + 1 {
            return MasterEvent::Incomplete {
                id,
                got: response.len() as u8,
            };
        }
        let (data, checksum) = (&response[..len], response[len]);
        if checksum != self.checksum.of(id, data) {
            return MasterEvent::Checksum { id };
        }
        self.data[..len].copy_from_slice(data);
        MasterEvent::Frame { id, len: slot.len }
    }
}

/// A frame a slave knows of: one it answers, or one it takes in.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct SlaveFrame {
    pub id: u8,
    pub len: u8,
    pub publishes: bool,
}

/// What a slave saw.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SlaveEvent {
    /// A frame it subscribes to, whole and right, which `Slave::data` holds.
    Received {
        id: u8,
        len: u8,
    },
    /// It answered this header.
    Published {
        id: u8,
    },
    Checksum {
        id: u8,
    },
    /// A header whose identifier's parity is wrong.
    Parity,
    /// A break not followed by the sync byte.
    NoSync,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum SlaveState {
    Idle,
    Sync,
    Identifier,
    Response {
        frame: SlaveFrame,
        got: u8,
    },
    /// Its own response, being heard back, which it ignores.
    Echo {
        left: u8,
    },
}

/// A slave node.
pub struct Slave<'a> {
    frames: &'a [SlaveFrame],
    checksum: Checksum,
    state: SlaveState,
    data: [u8; 9],
}

impl<'a> Slave<'a> {
    pub const fn new(frames: &'a [SlaveFrame], checksum: Checksum) -> Self {
        Self {
            frames,
            checksum,
            state: SlaveState::Idle,
            data: [0; 9],
        }
    }

    pub fn data(&self) -> &[u8] {
        &self.data[..8]
    }

    /// Takes what the UART read. `publish` is asked for the data of a frame it answers.
    pub fn on_event(
        &mut self,
        event: Event,
        uart: &mut dyn LinUart,
        publish: &mut dyn FnMut(u8, &mut [u8]),
    ) -> Option<SlaveEvent> {
        // A break starts again, whatever's going on.
        let byte = match event {
            Event::Break => {
                self.state = SlaveState::Sync;
                return None;
            }
            Event::Byte(byte) => byte,
        };
        match self.state {
            SlaveState::Idle => None,
            SlaveState::Sync => {
                if byte == SYNC {
                    self.state = SlaveState::Identifier;
                    None
                } else {
                    self.state = SlaveState::Idle;
                    Some(SlaveEvent::NoSync)
                }
            }
            SlaveState::Identifier => {
                let Some(id) = identifier(byte) else {
                    self.state = SlaveState::Idle;
                    return Some(SlaveEvent::Parity);
                };
                let Some(frame) = self.frames.iter().find(|frame| frame.id == id).copied() else {
                    self.state = SlaveState::Idle;
                    return None;
                };
                if frame.publishes {
                    let len = usize::from(frame.len);
                    let mut data = [0; 8];
                    publish(id, &mut data[..len]);
                    for byte in &data[..len] {
                        uart.write(*byte);
                    }
                    uart.write(self.checksum.of(id, &data[..len]));
                    self.state = SlaveState::Echo { left: frame.len + 1 };
                    return Some(SlaveEvent::Published { id });
                }
                self.state = SlaveState::Response { frame, got: 0 };
                None
            }
            SlaveState::Response { frame, got } => {
                self.data[usize::from(got)] = byte;
                let got = got + 1;
                if got <= frame.len {
                    self.state = SlaveState::Response { frame, got };
                    return None;
                }
                self.state = SlaveState::Idle;
                let len = usize::from(frame.len);
                if self.data[len] != self.checksum.of(frame.id, &self.data[..len]) {
                    return Some(SlaveEvent::Checksum { id: frame.id });
                }
                Some(SlaveEvent::Received {
                    id: frame.id,
                    len: frame.len,
                })
            }
            SlaveState::Echo { left } => {
                self.state = if left > 1 {
                    SlaveState::Echo { left: left - 1 }
                } else {
                    SlaveState::Idle
                };
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::vec::Vec;

    #[test]
    fn protected_identifiers_and_their_parity() {
        assert_eq!(protected_id(0x00), 0x80);
        assert_eq!(protected_id(0x01), 0xc1);
        assert_eq!(protected_id(0x3c), 0x3c);
        assert_eq!(protected_id(0x3d), 0x7d);
        for id in 0..64 {
            assert_eq!(identifier(protected_id(id)), Some(id));
            // Any one bit wrong is seen.
            for bit in 0..8 {
                assert_eq!(identifier(protected_id(id) ^ 1 << bit), None, "{id} {bit}");
            }
        }
    }

    #[test]
    fn checksums_as_the_specification_works_them() {
        // LIN 2.1's own example: an enhanced checksum of 0x4a, then 0x55, 0x93 and 0xe5.
        assert_eq!(enhanced_checksum(0x4a, &[0x55, 0x93, 0xe5]), 0xe6);
        assert_eq!(
            classic_checksum(&[0x55, 0x93, 0xe5]),
            !((0x55 + 0x93 + 0xe5 - 0xff) as u8)
        );
        assert_eq!(classic_checksum(&[]), 0xff);
        assert_eq!(classic_checksum(&[0xff; 8]), 0x00);
        // Diagnostic frames are classic whatever the cluster's frames are.
        assert_eq!(
            Checksum::Enhanced.of(MASTER_REQUEST, &[1, 2]),
            classic_checksum(&[1, 2])
        );
        assert_eq!(
            Checksum::Enhanced.of(0x10, &[1, 2]),
            enhanced_checksum(protected_id(0x10), &[1, 2])
        );
        // The sum of everything with its checksum, carries added in, is 0xff.
        let mut rng = crate::testutil::Rng::new(41);
        for _ in 0..1000 {
            let data: Vec<u8> = (0..rng.below(9)).map(|_| rng.next() as u8).collect();
            let mut all = data.clone();
            all.push(classic_checksum(&data));
            assert_eq!(classic_checksum(&all), 0);
        }
    }

    #[test]
    fn a_frame_takes_at_most_its_bits_and_four_tenths_more() {
        // 8 bytes at 19200: 124 bits, 6458 us, and 9042 at most.
        assert_eq!(frame_time_max_us(8, 19_200), 9041);
        assert_eq!(frame_time_max_us(1, 9600), 54 * 14 * 100_000 / 9600);
    }

    /// One wire: what anyone sends, everyone reads, the sender too. A node that's `dead` sends nothing, and
    /// `noise` flips a bit of the byte at that place on the wire.
    #[derive(Default)]
    struct Wire {
        rx: [VecDeque<Event>; 3],
        written: usize,
        noise: Option<usize>,
    }

    struct Port<'a> {
        wire: &'a mut Wire,
        dead: bool,
    }

    impl LinUart for Port<'_> {
        fn send_break(&mut self) {
            if !self.dead {
                self.wire.rx.iter_mut().for_each(|rx| rx.push_back(Event::Break));
            }
        }

        fn write(&mut self, byte: u8) {
            if self.dead {
                return;
            }
            let at = self.wire.written;
            self.wire.written += 1;
            let byte = if self.wire.noise == Some(at) { byte ^ 0x10 } else { byte };
            self.wire.rx.iter_mut().for_each(|rx| rx.push_back(Event::Byte(byte)));
        }

        fn read(&mut self) -> Option<Event> {
            None
        }
    }

    /// The master's view: it reads its own queue.
    struct MasterPort<'a>(&'a mut Wire);

    impl LinUart for MasterPort<'_> {
        fn send_break(&mut self) {
            Port {
                wire: self.0,
                dead: false,
            }
            .send_break();
        }

        fn write(&mut self, byte: u8) {
            Port {
                wire: self.0,
                dead: false,
            }
            .write(byte);
        }

        fn read(&mut self) -> Option<Event> {
            self.0.rx[0].pop_front()
        }
    }

    const TABLE: [Slot; 3] = [
        // The master's lamps command, to the first slave.
        Slot {
            id: 0x10,
            len: 2,
            publisher: Publisher::Master,
            delay_ms: 10,
        },
        // The first slave's switch states.
        Slot {
            id: 0x11,
            len: 4,
            publisher: Publisher::Slave,
            delay_ms: 10,
        },
        // The second slave's, which may not be there.
        Slot {
            id: 0x22,
            len: 8,
            publisher: Publisher::Slave,
            delay_ms: 15,
        },
    ];

    const FIRST: [SlaveFrame; 2] = [
        SlaveFrame {
            id: 0x10,
            len: 2,
            publishes: false,
        },
        SlaveFrame {
            id: 0x11,
            len: 4,
            publishes: true,
        },
    ];
    const SECOND: [SlaveFrame; 1] = [SlaveFrame {
        id: 0x22,
        len: 8,
        publishes: true,
    }];

    /// Runs the cluster a millisecond at a time, with a dead second slave if asked, and returns what the
    /// master and the first slave saw.
    type Seen<E> = Vec<(E, Vec<u8>)>;

    fn run(ms: u64, second_dead: bool, noise: Option<usize>) -> (Seen<MasterEvent>, Seen<SlaveEvent>) {
        let mut wire = Wire {
            noise,
            ..Wire::default()
        };
        let mut master = Master::new(&TABLE, 19_200, Checksum::Enhanced).unwrap();
        let mut first = Slave::new(&FIRST, Checksum::Enhanced);
        let mut second = Slave::new(&SECOND, Checksum::Enhanced);
        let mut counter = 0u8;
        let mut master_saw = Vec::new();
        let mut slave_saw = Vec::new();
        for now in 0..ms {
            if let Some(event) = master.poll(now, &mut MasterPort(&mut wire), &mut |_, data| {
                counter = counter.wrapping_add(1);
                data.fill(counter);
            }) {
                let len = if let MasterEvent::Frame { len, .. } = event {
                    usize::from(len)
                } else {
                    0
                };
                master_saw.push((event, master.data()[..len].to_vec()));
            }
            // The slaves react within the millisecond.
            while let Some(event) = wire.rx[1].pop_front() {
                let mut port = Port {
                    wire: &mut wire,
                    dead: false,
                };
                if let Some(seen) = first.on_event(event, &mut port, &mut |_, data| {
                    data.copy_from_slice(&[0xa1, 0xb2, 0xc3, 0xd4][..data.len()]);
                }) {
                    let len = if let SlaveEvent::Received { len, .. } = seen {
                        usize::from(len)
                    } else {
                        0
                    };
                    slave_saw.push((seen, first.data()[..len].to_vec()));
                }
            }
            while let Some(event) = wire.rx[2].pop_front() {
                let mut port = Port {
                    wire: &mut wire,
                    dead: second_dead,
                };
                second.on_event(event, &mut port, &mut |_, data| data.fill(0x22));
            }
        }
        (master_saw, slave_saw)
    }

    #[test]
    fn a_schedule_goes_round_with_each_frame_from_its_publisher() {
        let (master, slave) = run(36, false, None);
        assert_eq!(
            master,
            [
                (MasterEvent::Frame { id: 0x10, len: 2 }, std::vec![1, 1]),
                (
                    MasterEvent::Frame { id: 0x11, len: 4 },
                    std::vec![0xa1, 0xb2, 0xc3, 0xd4]
                ),
                (MasterEvent::Frame { id: 0x22, len: 8 }, std::vec![0x22; 8]),
            ]
        );
        assert_eq!(
            slave,
            [
                (SlaveEvent::Received { id: 0x10, len: 2 }, std::vec![1, 1]),
                (SlaveEvent::Published { id: 0x11 }, std::vec![]),
                // The next round's first, which started as the last slot ended, with the master's next data.
                (SlaveEvent::Received { id: 0x10, len: 2 }, std::vec![2, 2]),
            ]
        );
        // And round again, with the master's next data.
        let (master, slave) = run(71, false, None);
        assert_eq!(master.len(), 6);
        assert_eq!(slave[2], (SlaveEvent::Received { id: 0x10, len: 2 }, std::vec![2, 2]));
    }

    #[test]
    fn a_slave_that_does_not_answer_is_no_response() {
        let (master, _) = run(36, true, None);
        assert_eq!(master[2].0, MasterEvent::NoResponse { id: 0x22 });
        assert_eq!(master[1].0, MasterEvent::Frame { id: 0x11, len: 4 });
    }

    #[test]
    fn a_bit_flipped_on_the_wire_is_caught_where_it_lands() {
        // The master's first response byte, of the first frame: the slave finds the checksum wrong.
        let (_, slave) = run(11, false, Some(2));
        assert_eq!(slave[0].0, SlaveEvent::Checksum { id: 0x10 });
        // The sync byte: the slave never takes it as a header, and the master hears it wasn't what it sent.
        let (master, slave) = run(11, false, Some(0));
        assert_eq!(slave[0].0, SlaveEvent::NoSync);
        assert_eq!(master[0].0, MasterEvent::BitError { id: 0x10 });
        // The identifier: the parity says so.
        let (_, slave) = run(11, false, Some(1));
        assert_eq!(slave[0].0, SlaveEvent::Parity);
        // The slave's response: the master's checksum fails. The second frame's header is bytes 5 to 6.
        let (master, _) = run(21, false, Some(7));
        assert_eq!(master[1].0, MasterEvent::Checksum { id: 0x11 });
    }

    #[test]
    fn a_schedule_that_cannot_be_kept_is_refused() {
        let short = [Slot {
            id: 0x10,
            len: 8,
            publisher: Publisher::Slave,
            delay_ms: 5,
        }];
        assert_eq!(
            Master::new(&short, 19_200, Checksum::Enhanced).err(),
            Some(ScheduleError::SlotTooShort(0))
        );
        assert!(Master::new(&short, 115_200, Checksum::Enhanced).is_ok());
        let bad = [Slot {
            id: 0x40,
            len: 1,
            publisher: Publisher::Slave,
            delay_ms: 50,
        }];
        assert_eq!(
            Master::new(&bad, 19_200, Checksum::Enhanced).err(),
            Some(ScheduleError::BadSlot(0))
        );
        assert_eq!(
            Master::new(&[], 19_200, Checksum::Enhanced).err(),
            Some(ScheduleError::Empty)
        );
    }

    #[test]
    fn nonsense_on_the_wire_is_survived() {
        let mut rng = crate::testutil::Rng::new(42);
        let mut slave = Slave::new(&FIRST, Checksum::Classic);
        let mut wire = Wire::default();
        for _ in 0..100_000 {
            let event = if rng.below(10) == 0 {
                Event::Break
            } else {
                Event::Byte(rng.next() as u8)
            };
            let mut port = Port {
                wire: &mut wire,
                dead: false,
            };
            let _ = slave.on_event(event, &mut port, &mut |_, data| data.fill(1));
            wire.rx.iter_mut().for_each(VecDeque::clear);
        }
    }
}
