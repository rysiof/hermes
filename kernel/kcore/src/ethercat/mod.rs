//! An EtherCAT master, ETG.1000: it finds the slaves on a line, reads each one's EEPROM, gives each a station
//! address, sets up their sync managers and FMMUs to map their process data into one logical image, takes
//! them through the state machine to OP, and then exchanges the image each cycle by one LRW, held to its
//! working counter. With distributed clocks, it measures the line's delays and puts every clock in step with
//! the first's, which it then sends round each cycle.
//!
//! The master is over a `Link` that sends and takes raw Ethernet frames, with time passed in, so that it
//! knows nothing of the device: `hermes::ethercat` puts it on a network interface. A line is taken as it's
//! found, slave after slave with nothing branching off, which is what distributed clocks' arithmetic here
//! assumes. There's no mailbox, and so no CoE, FoE or EoE: only slaves whose process data is fixed.

pub mod frame;
pub mod sii;

use frame::{Command, FrameBuilder, FrameError, MAX_FRAME, datagrams, is_answer, physical, position};
use sii::{SmKind, SyncM};

/// The ESC registers a master uses, ETG.1000.4 §6.
pub mod reg {
    pub const TYPE: u16 = 0x0000;
    pub const FEATURES: u16 = 0x0008;
    pub const STATION_ADDRESS: u16 = 0x0010;
    pub const AL_CONTROL: u16 = 0x0120;
    pub const AL_STATUS: u16 = 0x0130;
    pub const AL_STATUS_CODE: u16 = 0x0134;
    pub const SII_CONTROL: u16 = 0x0502;
    pub const SII_DATA: u16 = 0x0508;
    pub const FMMU: u16 = 0x0600;
    pub const SM: u16 = 0x0800;
    pub const DC_RECEIVE: u16 = 0x0900;
    pub const DC_SYSTEM_TIME: u16 = 0x0910;
    pub const DC_RECEIVE_ECAT: u16 = 0x0918;
    pub const DC_OFFSET: u16 = 0x0920;
    pub const DC_DELAY: u16 = 0x0928;
    pub const DC_DIFFERENCE: u16 = 0x092c;
}

/// The application layer's states, ETG.1000.6.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u16)]
pub enum State {
    Init = 1,
    PreOp = 2,
    Boot = 3,
    SafeOp = 4,
    Op = 8,
}

/// The AL status's error bit, and AL control's for acknowledging one.
pub const AL_ERROR: u16 = 0x10;

/// What a link to the line has to do.
pub trait Link {
    /// Sends a whole frame, or says it couldn't.
    fn send(&mut self, frame: &[u8]) -> bool;
    /// A frame that's come, if one has, without waiting.
    fn receive(&mut self, buffer: &mut [u8]) -> Option<usize>;
    /// A clock in microseconds.
    fn now_us(&mut self) -> u64;
    /// Lets something else run while it waits.
    fn idle(&mut self) {}
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Error {
    /// The link wouldn't send.
    Link,
    /// No answer, after trying again.
    Timeout,
    NoSlaves,
    /// More slaves than the master has room for.
    TooManySlaves(u16),
    /// A datagram that this many slaves did, where it should have been that many.
    Wkc {
        got: u16,
        wanted: u16,
    },
    /// A slave's EEPROM, by its position, and what was wrong.
    Sii(u16, &'static str),
    /// A slave that wouldn't go to a state: its position, its AL status and the code it gave.
    State {
        position: u16,
        status: u16,
        code: u16,
    },
    /// More process data than the image holds.
    ImageTooBig,
    Frame(FrameError),
}

/// A slave, as the master found it.
#[derive(Clone, Copy, Debug)]
pub struct Slave {
    pub position: u16,
    pub station: u16,
    pub vendor: u32,
    pub product: u32,
    pub revision: u32,
    pub serial: u32,
    name: [u8; 32],
    name_length: u8,
    pub syncms: [SyncM; 4],
    /// Its process data's bytes, each way.
    pub outputs: u16,
    pub inputs: u16,
    /// Where they are in the logical image.
    pub output_at: u32,
    pub input_at: u32,
    /// Whether it has distributed clocks, and if so its delay from the reference and its clock's offset.
    pub dc: bool,
    pub delay_ns: u32,
    pub offset_ns: u64,
}

impl Slave {
    const NONE: Self = Self {
        position: 0,
        station: 0,
        vendor: 0,
        product: 0,
        revision: 0,
        serial: 0,
        name: [0; 32],
        name_length: 0,
        syncms: [SyncM::NONE; 4],
        outputs: 0,
        inputs: 0,
        output_at: 0,
        input_at: 0,
        dc: false,
        delay_ns: 0,
        offset_ns: 0,
    };

    /// Its name, from its EEPROM's strings.
    pub fn name(&self) -> &str {
        core::str::from_utf8(&self.name[..usize::from(self.name_length)]).unwrap_or("?")
    }

    fn sm(&self, kind: SmKind) -> Option<(usize, SyncM)> {
        self.syncms
            .iter()
            .copied()
            .enumerate()
            .find(|(_, sm)| sm.kind == kind && sm.length != 0)
    }
}

/// What the master's seen of the line.
#[derive(Clone, Copy, Default, Debug)]
pub struct Stats {
    pub frames: u32,
    /// Frames that never came back.
    pub lost: u32,
    pub cycles: u32,
    /// Cycles whose working counter wasn't what the line's slaves add up to.
    pub wkc_errors: u32,
}

/// One cycle of process data.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Cycle {
    pub wkc: u16,
    /// Whether every slave did its part: only then are the inputs taken.
    pub ok: bool,
    /// The reference clock's system time, with distributed clocks.
    pub system_time: Option<u64>,
}

/// How long to wait for a frame to come back, and how many times to send it.
pub const TIMEOUT_US: u64 = 50_000;
pub const ATTEMPTS: u32 = 3;
/// How long a slave has to reach a state it's asked for.
pub const STATE_TIMEOUT_US: u64 = 3_000_000;
/// The most bytes of process data, both ways.
pub const MAX_IMAGE: usize = 512;
/// Station addresses are given from here, in order of position.
pub const FIRST_STATION: u16 = 0x1000;

/// A clock's latched receive times: at port 0 and port 1, in its own time, and when the frame was processed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Latch {
    pub port0: u32,
    pub port1: u32,
    pub ecat: u64,
}

/// For a line with the reference clock first and the last slave's port 1 closed: each one's delay from
/// the reference, half the difference of the loops behind them, and the offset that puts its clock on the
/// reference's, which saw the same frame that much sooner.
pub fn line_clocks(latches: &[Latch], out: &mut [(u32, u64)]) {
    let last = latches.len().saturating_sub(1);
    let loop_of = |at: usize| {
        if at == last {
            0
        } else {
            latches[at].port1.wrapping_sub(latches[at].port0)
        }
    };
    let reference = loop_of(0);
    for (at, (latch, slot)) in latches.iter().zip(out.iter_mut()).enumerate() {
        let delay = reference.wrapping_sub(loop_of(at)) / 2;
        let offset = latches[0].ecat.wrapping_sub(latch.ecat).wrapping_add(u64::from(delay));
        *slot = (delay, offset);
    }
}

/// 0x092C, a sign and 31 bits of how far a clock is from the time that last came round.
pub fn difference(register: u32) -> i64 {
    let magnitude = i64::from(register & 0x7fff_ffff);
    if register & 0x8000_0000 != 0 {
        -magnitude
    } else {
        magnitude
    }
}

/// The working counter a cycle's LRW should come back with: each slave that's read adds one, and each
/// that's written two.
pub fn expected_wkc(slaves: &[Slave]) -> u16 {
    slaves
        .iter()
        .map(|slave| u16::from(slave.inputs != 0) + 2 * u16::from(slave.outputs != 0))
        .sum()
}

/// The master, with room for `N` slaves.
pub struct Master<L: Link, const N: usize = 8> {
    link: L,
    mac: [u8; 6],
    index: u8,
    slaves: [Slave; N],
    count: usize,
    out: [u8; MAX_FRAME],
    back: [u8; MAX_FRAME],
    outputs: usize,
    inputs: usize,
    expected: u16,
    /// The reference clock's station, once distributed clocks are set up.
    reference: Option<u16>,
    pub stats: Stats,
}

impl<L: Link, const N: usize> Master<L, N> {
    /// A master on a link, sending from the interface's address with its second bit clear, as the line's
    /// first slave sets it on each frame's way back: see `frame::is_answer`.
    pub fn new(link: L, mac: [u8; 6]) -> Self {
        let mut mac = mac;
        mac[0] &= !0x02;
        Self {
            link,
            mac,
            index: 0,
            slaves: [Slave::NONE; N],
            count: 0,
            out: [0; MAX_FRAME],
            back: [0; MAX_FRAME],
            outputs: 0,
            inputs: 0,
            expected: 0,
            reference: None,
            stats: Stats::default(),
        }
    }

    pub fn slaves(&self) -> &[Slave] {
        &self.slaves[..self.count]
    }

    pub fn link(&mut self) -> &mut L {
        &mut self.link
    }

    /// The process image's bytes: outputs first, then inputs.
    pub fn image_sizes(&self) -> (usize, usize) {
        (self.outputs, self.inputs)
    }

    pub fn expected_wkc(&self) -> u16 {
        self.expected
    }

    /// Waits for the answer to a frame sent with this index, and hands its datagrams on.
    fn answer(&mut self, index: u8, each: &mut dyn FnMut(usize, &[u8], u16)) -> bool {
        let deadline = self.link.now_us() + TIMEOUT_US;
        loop {
            if let Some(length) = self.link.receive(&mut self.back) {
                let frame = &self.back[..length.min(MAX_FRAME)];
                if is_answer(frame, self.mac, index) {
                    let mut at = 0;
                    let _ = datagrams(frame, &mut |datagram| {
                        each(at, datagram.data, datagram.wkc);
                        at += 1;
                    });
                    return true;
                }
                // Anything else on the wire isn't for this.
                continue;
            }
            if self.link.now_us() >= deadline {
                return false;
            }
            self.link.idle();
        }
    }

    /// One datagram, sent until it's answered: what's read comes back in `data`, and its working counter.
    pub fn one(&mut self, command: Command, address: u32, data: &mut [u8]) -> Result<u16, Error> {
        for _ in 0..ATTEMPTS {
            self.index = self.index.wrapping_add(1);
            let index = self.index;
            let mut builder = FrameBuilder::new(&mut self.out, self.mac);
            builder.push(command, index, address, data).map_err(Error::Frame)?;
            let length = builder.finish();
            if !self.link.send(&self.out[..length]) {
                return Err(Error::Link);
            }
            self.stats.frames += 1;
            let mut wkc = 0;
            if self.answer(index, &mut |_, back, count| {
                let length = back.len().min(data.len());
                data[..length].copy_from_slice(&back[..length]);
                wkc = count;
            }) {
                return Ok(wkc);
            }
            self.stats.lost += 1;
        }
        Err(Error::Timeout)
    }

    /// One datagram that so many slaves have to do.
    fn exactly(&mut self, wanted: u16, command: Command, address: u32, data: &mut [u8]) -> Result<(), Error> {
        let got = self.one(command, address, data)?;
        if got != wanted {
            return Err(Error::Wkc { got, wanted });
        }
        Ok(())
    }

    fn write_to(&mut self, station: u16, register: u16, data: &[u8]) -> Result<(), Error> {
        let mut copy = [0u8; 128];
        copy[..data.len()].copy_from_slice(data);
        self.exactly(1, Command::Fpwr, physical(station, register), &mut copy[..data.len()])
    }

    fn read_from<const M: usize>(&mut self, station: u16, register: u16) -> Result<[u8; M], Error> {
        let mut data = [0; M];
        self.exactly(1, Command::Fprd, physical(station, register), &mut data)?;
        Ok(data)
    }

    /// Finds the slaves, back to INIT with nothing mapped, gives each a station address, and reads their
    /// EEPROMs. Returns how many there are.
    pub fn scan(&mut self) -> Result<usize, Error> {
        self.count = 0;
        self.reference = None;
        let found = self.one(Command::Brd, physical(0, reg::TYPE), &mut [0])?;
        if found == 0 {
            return Err(Error::NoSlaves);
        }
        if usize::from(found) > N {
            return Err(Error::TooManySlaves(found));
        }
        let ack = (State::Init as u16 | AL_ERROR).to_le_bytes();
        self.exactly(found, Command::Bwr, physical(0, reg::AL_CONTROL), &mut [ack[0], ack[1]])?;
        self.exactly(found, Command::Bwr, physical(0, reg::FMMU), &mut [0; 128])?;
        self.exactly(found, Command::Bwr, physical(0, reg::SM), &mut [0; 32])?;
        for at in 0..found {
            let station = FIRST_STATION + at;
            let mut address = station.to_le_bytes();
            self.exactly(
                1,
                Command::Apwr,
                physical(position(at), reg::STATION_ADDRESS),
                &mut address,
            )?;
            let features = self.read_from::<2>(station, reg::FEATURES)?;
            self.slaves[usize::from(at)] = Slave {
                position: at,
                station,
                dc: features[0] & 0x04 != 0,
                ..Slave::NONE
            };
            self.count += 1;
            self.identify(usize::from(at))?;
        }
        self.request(State::Init)?;
        Ok(self.count)
    }

    /// Eight bytes of a slave's EEPROM from a word, or four if that's all it reads at once.
    fn sii(&mut self, station: u16, position: u16, word: u16) -> Result<([u8; 8], usize), Error> {
        let address = u32::from(word).to_le_bytes();
        self.write_to(
            station,
            reg::SII_CONTROL,
            &[0x00, 0x01, address[0], address[1], address[2], address[3]],
        )?;
        for _ in 0..100 {
            let control = u16::from_le_bytes(self.read_from::<2>(station, reg::SII_CONTROL)?);
            if control & 0x8000 != 0 {
                self.link.idle();
                continue;
            }
            if control & 0x7800 != 0 {
                return Err(Error::Sii(position, "an EEPROM error"));
            }
            let data = self.read_from::<8>(station, reg::SII_DATA)?;
            return Ok((data, if control & 0x0040 != 0 { 8 } else { 4 }));
        }
        Err(Error::Sii(position, "busy for ever"))
    }

    /// `out.len()` bytes of a slave's EEPROM from a word.
    fn sii_bytes(&mut self, station: u16, position: u16, word: u16, out: &mut [u8]) -> Result<(), Error> {
        let mut at = 0;
        while at < out.len() {
            let (data, length) = self.sii(station, position, word + (at / 2) as u16)?;
            let take = length.min(out.len() - at);
            out[at..at + take].copy_from_slice(&data[..take]);
            at += take;
        }
        Ok(())
    }

    /// Reads a slave's EEPROM: its identity, its name, and its sync managers.
    fn identify(&mut self, at: usize) -> Result<(), Error> {
        let (station, position) = (self.slaves[at].station, self.slaves[at].position);
        let mut head = [0u8; 32];
        self.sii_bytes(station, position, 0, &mut head)?;
        let config: &[u8; 16] = head[..16].try_into().unwrap_or(&[0; 16]);
        if !sii::config_ok(config) {
            return Err(Error::Sii(position, "the configuration area's checksum is wrong"));
        }
        let word = |at: usize| u32::from_le_bytes([head[at], head[at + 1], head[at + 2], head[at + 3]]);
        let slave = &mut self.slaves[at];
        (slave.vendor, slave.product, slave.revision, slave.serial) = (word(16), word(20), word(24), word(28));

        let mut strings = [0u8; 128];
        let mut name_index = 0;
        let mut syncms = [SyncM::NONE; 4];
        let mut word = sii::CATEGORIES;
        for _ in 0..64 {
            let mut header = [0u8; 4];
            self.sii_bytes(station, position, word, &mut header)?;
            let kind = u16::from_le_bytes([header[0], header[1]]);
            let size = u16::from_le_bytes([header[2], header[3]]);
            if kind == sii::END {
                break;
            }
            let mut data = [0u8; 128];
            let length = (usize::from(size) * 2).min(data.len());
            if matches!(kind, sii::STRINGS | sii::GENERAL | sii::SYNCM) {
                self.sii_bytes(station, position, word + 2, &mut data[..length])?;
            }
            match kind {
                sii::STRINGS => strings = data,
                sii::GENERAL => name_index = data[3],
                sii::SYNCM => {
                    sii::sync_managers(&data[..length], &mut syncms);
                }
                _ => {}
            }
            word = word
                .checked_add(2 + size)
                .ok_or(Error::Sii(position, "categories past its end"))?;
        }
        let slave = &mut self.slaves[at];
        slave.syncms = syncms;
        if let Some(name) = sii::string(&strings, name_index) {
            let length = name.len().min(slave.name.len());
            slave.name[..length].copy_from_slice(&name[..length]);
            slave.name_length = length as u8;
        }
        Ok(())
    }

    /// Asks every slave for a state, and waits for each to be in it. Each that refuses has its error
    /// acknowledged, so that it can be asked again, and the first is the error.
    pub fn request(&mut self, state: State) -> Result<(), Error> {
        let control = (state as u16).to_le_bytes();
        for at in 0..self.count {
            self.write_to(self.slaves[at].station, reg::AL_CONTROL, &control)?;
        }
        let deadline = self.link.now_us() + STATE_TIMEOUT_US;
        let mut first = None;
        for at in 0..self.count {
            let (station, position) = (self.slaves[at].station, self.slaves[at].position);
            loop {
                let answer = self.read_from::<6>(station, reg::AL_STATUS)?;
                let status = u16::from_le_bytes([answer[0], answer[1]]);
                if status & AL_ERROR != 0 {
                    let code = u16::from_le_bytes([answer[4], answer[5]]);
                    let ack = (status & 0x0f | AL_ERROR).to_le_bytes();
                    self.write_to(station, reg::AL_CONTROL, &ack)?;
                    first.get_or_insert(Error::State { position, status, code });
                    break;
                }
                if status & 0x0f == state as u16 {
                    break;
                }
                if self.link.now_us() >= deadline {
                    first.get_or_insert(Error::State {
                        position,
                        status,
                        code: 0,
                    });
                    break;
                }
                self.link.idle();
            }
        }
        first.map_or(Ok(()), Err)
    }

    /// Lays the slaves' process data out in one image, outputs and then inputs, and sets up their sync
    /// managers and FMMUs to it. In PREOP, before SAFEOP.
    pub fn configure(&mut self) -> Result<(), Error> {
        let mut outputs = 0u32;
        for slave in &mut self.slaves[..self.count] {
            slave.outputs = slave.sm(SmKind::Outputs).map_or(0, |(_, sm)| sm.length);
            slave.inputs = slave.sm(SmKind::Inputs).map_or(0, |(_, sm)| sm.length);
            slave.output_at = outputs;
            outputs += u32::from(slave.outputs);
        }
        let mut inputs = 0u32;
        for slave in &mut self.slaves[..self.count] {
            slave.input_at = outputs + inputs;
            inputs += u32::from(slave.inputs);
        }
        if (outputs + inputs) as usize > MAX_IMAGE {
            return Err(Error::ImageTooBig);
        }
        (self.outputs, self.inputs) = (outputs as usize, inputs as usize);
        for at in 0..self.count {
            let slave = self.slaves[at];
            let mut fmmu = 0;
            for (kind, logical, length, direction) in [
                (SmKind::Outputs, slave.output_at, slave.outputs, 2u8),
                (SmKind::Inputs, slave.input_at, slave.inputs, 1u8),
            ] {
                let Some((index, sm)) = slave.sm(kind) else {
                    continue;
                };
                self.write_to(slave.station, reg::SM + 8 * index as u16, &sm.registers())?;
                let logical = logical.to_le_bytes();
                let length = length.to_le_bytes();
                let start = sm.start.to_le_bytes();
                let entry = [
                    logical[0], logical[1], logical[2], logical[3], length[0], length[1], 0, 7, start[0], start[1], 0,
                    direction, 1, 0, 0, 0,
                ];
                self.write_to(slave.station, reg::FMMU + 16 * fmmu, &entry)?;
                fmmu += 1;
            }
        }
        self.expected = expected_wkc(self.slaves());
        Ok(())
    }

    /// One cycle: the outputs written and the inputs read by one LRW of the whole image, and with distributed
    /// clocks the reference's time sent round by an FRMW in the same frame. The inputs are taken only if the
    /// working counter is what every slave doing its part adds up to; otherwise they're left as they were.
    pub fn cycle(&mut self, outputs: &[u8], inputs: &mut [u8]) -> Result<Cycle, Error> {
        let (out, total) = (self.outputs, self.outputs + self.inputs);
        let mut image = [0u8; MAX_IMAGE];
        let length = outputs.len().min(out);
        image[..length].copy_from_slice(&outputs[..length]);
        self.index = self.index.wrapping_add(1);
        let index = self.index;
        let mut builder = FrameBuilder::new(&mut self.out, self.mac);
        builder
            .push(Command::Lrw, index, 0, &image[..total])
            .map_err(Error::Frame)?;
        if let Some(reference) = self.reference {
            builder
                .push(Command::Frmw, index, physical(reference, reg::DC_SYSTEM_TIME), &[0; 8])
                .map_err(Error::Frame)?;
        }
        let frame_length = builder.finish();
        if !self.link.send(&self.out[..frame_length]) {
            return Err(Error::Link);
        }
        self.stats.frames += 1;
        let expected = self.expected;
        let mut cycle = Cycle {
            wkc: 0,
            ok: false,
            system_time: None,
        };
        let came = self.answer(index, &mut |at, data, wkc| match at {
            0 => {
                cycle.wkc = wkc;
                cycle.ok = wkc == expected && data.len() == total;
                if cycle.ok {
                    let length = inputs.len().min(total - out);
                    inputs[..length].copy_from_slice(&data[out..out + length]);
                }
            }
            _ => {
                cycle.system_time = data.try_into().ok().map(u64::from_le_bytes);
            }
        });
        if !came {
            self.stats.lost += 1;
            return Err(Error::Timeout);
        }
        self.stats.cycles += 1;
        if !cycle.ok {
            self.stats.wkc_errors += 1;
        }
        Ok(cycle)
    }

    /// Distributed clocks: every clock's receive times latched by one broadcast, the line's delays and each
    /// clock's offset from the first's worked out and written, and the reference's time sent round a few times.
    /// Returns the furthest any clock then is from it, in nanoseconds, or None with no clocks.
    pub fn setup_clocks(&mut self) -> Result<Option<i64>, Error> {
        let clocks = self.slaves[..self.count].iter().filter(|slave| slave.dc).count() as u16;
        if clocks == 0 {
            return Ok(None);
        }
        self.exactly(
            self.count as u16,
            Command::Bwr,
            physical(0, reg::DC_RECEIVE),
            &mut [0; 4],
        )?;
        let mut latches = [Latch {
            port0: 0,
            port1: 0,
            ecat: 0,
        }; N];
        let mut stations = [0u16; N];
        let mut found = 0;
        for at in 0..self.count {
            let slave = self.slaves[at];
            if !slave.dc {
                continue;
            }
            let ports = self.read_from::<8>(slave.station, reg::DC_RECEIVE)?;
            let ecat = self.read_from::<8>(slave.station, reg::DC_RECEIVE_ECAT)?;
            latches[found] = Latch {
                port0: u32::from_le_bytes([ports[0], ports[1], ports[2], ports[3]]),
                port1: u32::from_le_bytes([ports[4], ports[5], ports[6], ports[7]]),
                ecat: u64::from_le_bytes(ecat),
            };
            stations[found] = slave.station;
            found += 1;
        }
        let mut clocks_of = [(0u32, 0u64); N];
        line_clocks(&latches[..found], &mut clocks_of[..found]);
        for (at, &(delay, offset)) in clocks_of[..found].iter().enumerate().skip(1) {
            self.write_to(stations[at], reg::DC_OFFSET, &offset.to_le_bytes())?;
            self.write_to(stations[at], reg::DC_DELAY, &delay.to_le_bytes())?;
            if let Some(slave) = self.slaves[..self.count]
                .iter_mut()
                .find(|slave| slave.station == stations[at])
            {
                (slave.delay_ns, slave.offset_ns) = (delay, offset);
            }
        }
        self.reference = Some(stations[0]);
        for _ in 0..8 {
            self.one(Command::Frmw, physical(stations[0], reg::DC_SYSTEM_TIME), &mut [0; 8])?;
        }
        let mut worst = 0i64;
        for &station in &stations[1..found] {
            let register = u32::from_le_bytes(self.read_from::<4>(station, reg::DC_DIFFERENCE)?);
            worst = worst.max(difference(register).abs());
        }
        Ok(Some(worst))
    }

    /// Every slave's AL status, by one broadcast read, and how many answered.
    pub fn states(&mut self) -> Result<(u16, u16), Error> {
        let mut status = [0; 2];
        let count = self.one(Command::Brd, physical(0, reg::AL_STATUS), &mut status)?;
        Ok((u16::from_le_bytes(status), count))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lines_clocks_by_its_delays_and_offsets() {
        // Three clocks, 500 ns a hop, each at an offset of its own: the times they'd latch from one frame.
        let offsets = [1_000_000_123u64, 7_777_777_777, 42_000_000_000];
        let start = 5_000_000_000u64;
        let latches: std::vec::Vec<Latch> = (0..3u64)
            .map(|at| {
                let arrive = start + at * 500;
                let back = arrive + 2 * (2 - at) * 500;
                Latch {
                    port0: (arrive + offsets[at as usize]) as u32,
                    port1: (back + offsets[at as usize]) as u32,
                    ecat: arrive + offsets[at as usize],
                }
            })
            .collect();
        let mut out = [(0, 0); 3];
        line_clocks(&latches, &mut out);
        assert_eq!(out.map(|(delay, _)| delay), [0, 500, 1000]);
        for at in 0..3 {
            // Its clock plus its offset is the reference's, at any one moment.
            let moment = 9_000_000_000u64;
            assert_eq!((moment + offsets[at]).wrapping_add(out[at].1), moment + offsets[0]);
        }
    }

    #[test]
    fn differences_are_a_sign_and_a_magnitude() {
        assert_eq!(difference(5), 5);
        assert_eq!(difference(0x8000_0005), -5);
        assert_eq!(difference(0x7fff_ffff), 0x7fff_ffff);
    }

    #[test]
    fn the_working_counter_is_one_for_each_read_and_two_for_each_write() {
        let mut slaves = [Slave::NONE; 3];
        slaves[0].outputs = 1;
        slaves[1].inputs = 1;
        (slaves[2].outputs, slaves[2].inputs) = (2, 4);
        assert_eq!(expected_wkc(&slaves), 2 + 1 + 3);
        assert_eq!(expected_wkc(&slaves[..1]), 2);
    }
}
