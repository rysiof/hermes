//! CAN with no hardware in sight: frames, filters, the arithmetic of bit timing, and what every driver
//! of a controller does the same way. The drivers in `hermes_drivers::can` only open registers.
//!
//! Classic CAN only: frames of up to 8 bytes, as nothing here does CAN FD.

pub mod dronecan;
pub mod isotp;
pub mod loopback;
pub mod sja1000;
pub mod xcan;

/// Why a CAN request failed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CanError {
    /// An identifier or a length that a frame can't have.
    InvalidFrame,
    /// Bit timing the controller can't do, or a bit rate that comes to none it can.
    InvalidTiming,
    /// This has to be done with the controller stopped, or it's already running.
    Started,
    /// This needs the controller running.
    Stopped,
    /// The hardware can't do this.
    Unsupported,
    /// All the filter slots are taken.
    NoFilterSlot,
    /// No such filter.
    NoSuchFilter,
    /// The controller's bus-off, and won't transmit until it's recovered.
    BusOff,
    /// A frame didn't get onto the bus in time, and it's been taken back. On a real bus that's often
    /// nobody else being there to acknowledge it.
    Timeout,
    /// Somebody else has it, and this caller can't wait.
    Busy,
    /// The hardware isn't answering as it should.
    Device,
}

/// A frame's identifier, of one kind or the other. A filter never matches both.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Id {
    Standard(u16),
    Extended(u32),
}

pub const MAX_STANDARD_ID: u16 = 0x7ff;
pub const MAX_EXTENDED_ID: u32 = 0x1fff_ffff;
pub const MAX_DATA: usize = 8;

impl Id {
    pub const fn is_valid(self) -> bool {
        match self {
            Id::Standard(id) => id <= MAX_STANDARD_ID,
            Id::Extended(id) => id <= MAX_EXTENDED_ID,
        }
    }

    pub const fn raw(self) -> u32 {
        match self {
            Id::Standard(id) => id as u32,
            Id::Extended(id) => id,
        }
    }
}

/// One frame. Data past `len` is always zero, so that two frames that are the same compare the same.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Frame {
    id: Id,
    remote: bool,
    len: u8,
    data: [u8; MAX_DATA],
}

impl Frame {
    /// A data frame.
    pub fn data(id: Id, data: &[u8]) -> Result<Self, CanError> {
        if !id.is_valid() || data.len() > MAX_DATA {
            return Err(CanError::InvalidFrame);
        }
        let mut bytes = [0; MAX_DATA];
        bytes[..data.len()].copy_from_slice(data);
        Ok(Self {
            id,
            remote: false,
            len: data.len() as u8,
            data: bytes,
        })
    }

    /// A request for someone else's data. It says how much, and carries none.
    pub fn remote(id: Id, len: u8) -> Result<Self, CanError> {
        if !id.is_valid() || usize::from(len) > MAX_DATA {
            return Err(CanError::InvalidFrame);
        }
        Ok(Self {
            id,
            remote: true,
            len,
            data: [0; MAX_DATA],
        })
    }

    pub const fn id(&self) -> Id {
        self.id
    }

    pub const fn is_remote(&self) -> bool {
        self.remote
    }

    /// How long it says it is, which for a remote frame is what it's asking for.
    pub const fn len(&self) -> usize {
        self.len as usize
    }

    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Its bytes. A remote frame has none, whatever its length says.
    pub fn bytes(&self) -> &[u8] {
        if self.remote {
            &[]
        } else {
            &self.data[..self.len as usize]
        }
    }

    /// How much of the bus's time it needs, in bits, without stuffing: what a test of sharing a bus needs.
    pub const fn nominal_bits(&self) -> u32 {
        let header = match self.id {
            Id::Standard(_) => 44,
            Id::Extended(_) => 64,
        };
        header + if self.remote { 0 } else { self.len as u32 * 8 }
    }
}

/// What a controller keeps: frames whose identifier matches `id` in the bits of `mask`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Filter {
    pub id: Id,
    pub mask: u32,
}

impl Filter {
    /// Exactly this identifier.
    pub const fn exact(id: Id) -> Self {
        Self {
            id,
            mask: match id {
                Id::Standard(_) => MAX_STANDARD_ID as u32,
                Id::Extended(_) => MAX_EXTENDED_ID,
            },
        }
    }

    pub const fn new(id: Id, mask: u32) -> Self {
        Self { id, mask }
    }

    /// Every frame of a kind.
    pub const fn all_standard() -> Self {
        Self::new(Id::Standard(0), 0)
    }

    pub const fn all_extended() -> Self {
        Self::new(Id::Extended(0), 0)
    }

    pub fn is_valid(&self) -> bool {
        self.id.is_valid()
            && match self.id {
                Id::Standard(_) => self.mask <= u32::from(MAX_STANDARD_ID),
                Id::Extended(_) => self.mask <= MAX_EXTENDED_ID,
            }
    }

    pub fn matches(&self, frame: &Frame) -> bool {
        let same_kind = matches!(
            (self.id, frame.id),
            (Id::Standard(_), Id::Standard(_)) | (Id::Extended(_), Id::Extended(_))
        );
        same_kind && (self.id.raw() ^ frame.id.raw()) & self.mask == 0
    }
}

/// How a controller treats the bus.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    Normal,
    /// What it sends comes back to it, and doesn't need acknowledging.
    Loopback,
    /// It hears, and doesn't drive the bus at all: no acknowledgements, and nothing sent.
    ListenOnly,
}

/// As CAN's specification names the states of a node, and stopped for one that's not on the bus.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State {
    ErrorActive,
    ErrorWarning,
    ErrorPassive,
    BusOff,
    Stopped,
}

/// A controller's error counters.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct ErrorCounts {
    pub tx: u8,
    pub rx: u8,
}

/// Bit timing, in time quanta of `prescaler` clocks each. A bit is one quantum, then these three
/// segments. Only their sum before the sample point matters to hardware with no separate propagation
/// segment, so `prop` may be zero.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Timing {
    pub sjw: u16,
    pub prop: u16,
    pub phase1: u16,
    pub phase2: u16,
    pub prescaler: u16,
}

impl Timing {
    /// One quantum for synchronising, and the rest.
    pub const fn quanta(&self) -> u32 {
        1 + self.prop as u32 + self.phase1 as u32 + self.phase2 as u32
    }

    /// In thousandths of the bit.
    pub const fn sample_point(&self) -> u32 {
        (1 + self.prop as u32 + self.phase1 as u32) * 1000 / self.quanta()
    }

    /// In bits per second, off a core clock of this frequency.
    pub const fn bitrate(&self, core_clock: u32) -> u32 {
        core_clock / (self.prescaler as u32 * self.quanta())
    }

    pub const fn is_within(&self, min: &Timing, max: &Timing) -> bool {
        self.sjw >= min.sjw
            && self.sjw <= max.sjw
            && self.prop >= min.prop
            && self.prop <= max.prop
            && self.phase1 >= min.phase1
            && self.phase1 <= max.phase1
            && self.phase2 >= min.phase2
            && self.phase2 <= max.phase2
            && self.prescaler >= min.prescaler
            && self.prescaler <= max.prescaler
            && self.sjw <= self.phase1
            && self.sjw <= self.phase2
    }
}

/// CiA's advice, as Zephyr's: later in the bit at slower rates.
pub const fn sample_point_for(bitrate: u32) -> u32 {
    if bitrate > 800_000 {
        750
    } else if bitrate > 500_000 {
        800
    } else {
        875
    }
}

/// Splits this many quanta so that the sample point comes as near as it can to `sample_point`, in
/// thousandths. The error comes back with it.
fn split_quanta(total: u32, sample_point: u32, min: &Timing, max: &Timing) -> Option<(Timing, u32)> {
    let mut best: Option<(Timing, u32)> = None;
    let min_phase2 = u32::from(min.phase2);
    let max_phase2 = u32::from(max.phase2);
    for phase2 in min_phase2..=max_phase2 {
        let Some(before) = total.checked_sub(1 + phase2) else {
            break;
        };
        if before < u32::from(min.prop) + u32::from(min.phase1) || before > u32::from(max.prop) + u32::from(max.phase1)
        {
            continue;
        }
        // All that can go in the phase segment goes there, as it's the one that can be resynchronised.
        let phase1 = before.saturating_sub(u32::from(min.prop)).min(u32::from(max.phase1));
        let prop = before - phase1;
        let reached = (total - phase2) * 1000 / total;
        let error = reached.abs_diff(sample_point);
        if best.is_none_or(|(_, least)| error < least) {
            let timing = Timing {
                sjw: 0,
                prop: prop as u16,
                phase1: phase1 as u16,
                phase2: phase2 as u16,
                prescaler: 0,
            };
            best = Some((timing, error));
        }
    }
    best
}

/// The best timing for a bit rate on this core clock and hardware. A sample point of zero means CiA's
/// advice for that rate. As Zephyr's, what it finds has an exact whole number of quanta to a bit, and
/// the sample point comes as near as the hardware allows, up to `max_error` thousandths away.
pub fn calc_timing(
    core_clock: u32,
    bitrate: u32,
    sample_point: u32,
    max_error: u32,
    min: &Timing,
    max: &Timing,
) -> Result<Timing, CanError> {
    if bitrate == 0 || sample_point >= 1000 || core_clock == 0 {
        return Err(CanError::InvalidTiming);
    }
    let sample_point = if sample_point == 0 {
        sample_point_for(bitrate)
    } else {
        sample_point
    };
    let most_quanta = 1 + u32::from(max.prop) + u32::from(max.phase1) + u32::from(max.phase2);
    let least = (core_clock / (most_quanta * bitrate))
        .max(u32::from(min.prescaler))
        .max(1);
    let mut best: Option<(Timing, u32)> = None;
    for prescaler in least..=u32::from(max.prescaler) {
        if !core_clock.is_multiple_of(prescaler * bitrate) {
            continue;
        }
        let total = core_clock / (prescaler * bitrate);
        let Some((mut timing, error)) = split_quanta(total, sample_point, min, max) else {
            continue;
        };
        if best.is_none_or(|(_, least)| error < least) {
            timing.prescaler = prescaler as u16;
            best = Some((timing, error));
            if error == 0 {
                break;
            }
        }
    }
    let (mut timing, error) = best.ok_or(CanError::InvalidTiming)?;
    if error > max_error {
        return Err(CanError::InvalidTiming);
    }
    timing.sjw = (timing.phase2 / 2).min(timing.phase1).clamp(min.sjw.max(1), max.sjw);
    Ok(timing)
}

/// The most a filter table holds: enough for what a node really listens for, and little enough to
/// be free of a heap.
pub const MAX_FILTERS: usize = 16;

/// Called with each frame that a filter keeps. It runs in an interrupt on real hardware, so it's quick.
pub type RxHandler = fn(&Frame, usize);

/// A filter that's been added, to take away again.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct FilterId(pub u8);

/// Who wants what, for a controller to look through per frame. No controller's hardware filters are
/// enough to say this with, so all of them accept everything and this decides.
#[derive(Clone, Copy)]
pub struct FilterTable {
    slots: [Option<(Filter, RxHandler, usize)>; MAX_FILTERS],
}

impl FilterTable {
    pub const fn new() -> Self {
        Self {
            slots: [None; MAX_FILTERS],
        }
    }

    pub fn add(&mut self, filter: Filter, handler: RxHandler, arg: usize) -> Result<FilterId, CanError> {
        if !filter.is_valid() {
            return Err(CanError::InvalidFrame);
        }
        let free = self
            .slots
            .iter()
            .position(Option::is_none)
            .ok_or(CanError::NoFilterSlot)?;
        self.slots[free] = Some((filter, handler, arg));
        Ok(FilterId(free as u8))
    }

    pub fn remove(&mut self, id: FilterId) -> Result<(), CanError> {
        let slot = self.slots.get_mut(usize::from(id.0)).ok_or(CanError::NoSuchFilter)?;
        slot.take().map(|_| ()).ok_or(CanError::NoSuchFilter)
    }

    /// Each handler a frame's for, as many as there are filters that match, from `start` on, with
    /// the next place to go on from: so that a driver can call each with nothing held.
    pub fn next_match(&self, frame: &Frame, start: usize) -> Option<(RxHandler, usize, usize)> {
        self.slots.iter().enumerate().skip(start).find_map(|(index, slot)| {
            let (filter, handler, arg) = (*slot)?;
            filter.matches(frame).then_some((handler, arg, index + 1))
        })
    }
}

impl Default for FilterTable {
    fn default() -> Self {
        Self::new()
    }
}

/// What's different from one controller to another, under `hermes_drivers::can::Controller`, which adds the
/// filters and whatever sharing the driver needs.
pub trait CanChip {
    fn timing_min(&self) -> Timing;
    fn timing_max(&self) -> Timing;
    /// From anything to stopped, and otherwise as it says. It's only called once.
    fn init(&mut self) -> Result<(), CanError>;
    fn set_timing(&mut self, timing: &Timing) -> Result<(), CanError>;
    fn set_mode(&mut self, mode: Mode) -> Result<(), CanError>;
    fn start(&mut self) -> Result<(), CanError>;
    fn stop(&mut self) -> Result<(), CanError>;
    /// Puts a frame in the way of being sent. There's only ever one at a time.
    fn begin_send(&mut self, frame: &Frame) -> Result<(), CanError>;
    /// Whether the one it was given has gone.
    fn send_finished(&mut self) -> bool;
    /// Takes it back, so that it won't go whenever somebody turns up to acknowledge it.
    fn abort_send(&mut self) -> Result<(), CanError>;
    /// The next received frame, taken out of the hardware. `Device` if what it has isn't a frame.
    fn receive(&mut self) -> Result<Option<Frame>, CanError>;
    /// Whatever is needed for its interrupt to be over, with no frames left in it. It's not an error
    /// to call this at any time.
    fn acknowledge(&mut self) {}
    /// Whether frames have been lost for lack of room since last asked.
    fn take_overrun(&mut self) -> bool {
        false
    }
    fn state(&mut self) -> (State, ErrorCounts);
}

/// One frame, start to finish, as drivers do it, each step of which a driver can do with the chip to itself and
/// let it go again between: nothing here takes long, and waiting for the bus might.
pub fn send_waiting<C: CanChip>(chip: &mut C, frame: &Frame, polls: u32) -> Result<(), CanError> {
    chip.begin_send(frame)?;
    if (0..polls).any(|_| chip.send_finished()) {
        return Ok(());
    }
    chip.abort_send()?;
    Err(CanError::Timeout)
}

/// A CAN controller. A device of this class has `&'static dyn CanController` as its `api`.
pub trait CanController: Sync {
    /// The frequency timing is in quanta of.
    fn core_clock(&self) -> u32;
    fn timing_min(&self) -> Timing;
    fn timing_max(&self) -> Timing;

    /// Only with the controller stopped.
    fn set_timing(&self, timing: &Timing) -> Result<(), CanError>;
    /// Only with the controller stopped.
    fn set_mode(&self, mode: Mode) -> Result<(), CanError>;
    fn start(&self) -> Result<(), CanError>;
    /// Takes it off the bus. Frames not yet sent are dropped.
    fn stop(&self) -> Result<(), CanError>;

    /// Sends one, and returns when it's been sent. If the bus doesn't take it in time, as it won't if nobody
    /// else is on it, it's taken back, and that's a `Timeout`.
    fn send(&self, frame: &Frame) -> Result<(), CanError>;

    /// Asks for `handler(frame, arg)` for each frame this matches. If several match, they're each called.
    fn add_rx_filter(&self, filter: Filter, handler: RxHandler, arg: usize) -> Result<FilterId, CanError>;
    /// Once this returns, it won't be called.
    fn remove_rx_filter(&self, id: FilterId) -> Result<(), CanError>;

    /// Hands received frames to their filters if an interrupt hasn't, for a driver that's polled.
    fn poll(&self) {}

    fn state(&self) -> Result<(State, ErrorCounts), CanError>;

    /// How many times frames have been lost because nothing took them out of the hardware in time.
    fn overruns(&self) -> u32;

    /// Works out timing for a bit rate, and sets it.
    fn set_bitrate(&self, bitrate: u32) -> Result<(), CanError> {
        let timing = calc_timing(
            self.core_clock(),
            bitrate,
            0,
            DEFAULT_SAMPLE_POINT_MARGIN,
            &self.timing_min(),
            &self.timing_max(),
        )?;
        self.set_timing(&timing)
    }
}

/// How many thousandths from what was asked for a sample point can be, as Zephyr's default.
pub const DEFAULT_SAMPLE_POINT_MARGIN: u32 = 50;

#[cfg(test)]
mod tests {
    use super::*;

    const MIN: Timing = Timing {
        sjw: 1,
        prop: 0,
        phase1: 1,
        phase2: 1,
        prescaler: 1,
    };
    const MAX: Timing = Timing {
        sjw: 4,
        prop: 0,
        phase1: 16,
        phase2: 8,
        prescaler: 64,
    };

    fn never(_: &Frame, _: usize) {}
    fn also_never(_: &Frame, _: usize) {}

    #[test]
    fn identifiers_of_each_kind_stop_at_their_own_width() {
        assert!(Frame::data(Id::Standard(0x7ff), &[]).is_ok());
        assert_eq!(Frame::data(Id::Standard(0x800), &[]), Err(CanError::InvalidFrame));
        assert!(Frame::data(Id::Extended(0x1fff_ffff), &[]).is_ok());
        assert_eq!(Frame::data(Id::Extended(0x2000_0000), &[]), Err(CanError::InvalidFrame));
    }

    #[test]
    fn a_frame_holds_up_to_8_bytes_and_a_remote_one_none() {
        assert_eq!(Frame::data(Id::Standard(1), &[0; 9]), Err(CanError::InvalidFrame));
        assert_eq!(Frame::data(Id::Standard(1), &[7; 8]).unwrap().bytes(), &[7; 8]);
        let remote = Frame::remote(Id::Standard(1), 4).unwrap();
        assert_eq!((remote.len(), remote.bytes().len(), remote.is_remote()), (4, 0, true));
        assert_eq!(Frame::remote(Id::Standard(1), 9), Err(CanError::InvalidFrame));
    }

    #[test]
    fn a_filter_goes_by_its_mask_and_never_across_kinds() {
        let frame = Frame::data(Id::Standard(0x123), &[]).unwrap();
        assert!(Filter::exact(Id::Standard(0x123)).matches(&frame));
        assert!(!Filter::exact(Id::Standard(0x122)).matches(&frame));
        assert!(Filter::new(Id::Standard(0x120), 0x7f0).matches(&frame));
        assert!(!Filter::new(Id::Standard(0x130), 0x7f0).matches(&frame));
        assert!(Filter::all_standard().matches(&frame));
        // The same number, as the other kind of identifier, is a different identifier.
        assert!(!Filter::exact(Id::Extended(0x123)).matches(&frame));
        assert!(!Filter::all_extended().matches(&frame));
        assert!(Filter::all_extended().matches(&Frame::data(Id::Extended(0x1234_5678), &[]).unwrap()));
    }

    #[test]
    fn a_filter_table_hands_out_slots_and_takes_them_back() {
        let mut table = FilterTable::new();
        let first = table.add(Filter::all_standard(), never, 1).unwrap();
        assert_eq!(first, FilterId(0));
        let second = table.add(Filter::all_standard(), also_never, 2).unwrap();
        table.remove(first).unwrap();
        assert_eq!(table.remove(first), Err(CanError::NoSuchFilter));
        assert_eq!(table.remove(FilterId(200)), Err(CanError::NoSuchFilter));
        assert_eq!(table.add(Filter::all_standard(), never, 3).unwrap(), first);
        table.remove(second).unwrap();
        for _ in 1..MAX_FILTERS {
            table.add(Filter::all_standard(), never, 0).unwrap();
        }
        assert_eq!(table.add(Filter::all_standard(), never, 0), Err(CanError::NoFilterSlot));
        assert_eq!(
            table.add(Filter::new(Id::Standard(0), 0x800), never, 0),
            Err(CanError::InvalidFrame)
        );
    }

    #[test]
    fn a_frame_goes_to_every_filter_that_keeps_it_in_turn() {
        let mut table = FilterTable::new();
        table.add(Filter::exact(Id::Standard(5)), never, 10).unwrap();
        table.add(Filter::exact(Id::Standard(6)), never, 20).unwrap();
        table.add(Filter::all_standard(), never, 30).unwrap();
        let frame = Frame::data(Id::Standard(5), &[]).unwrap();
        let (_, arg, next) = table.next_match(&frame, 0).unwrap();
        assert_eq!((arg, next), (10, 1));
        let (_, arg, next) = table.next_match(&frame, next).unwrap();
        assert_eq!((arg, next), (30, 3));
        assert!(table.next_match(&frame, next).is_none());
    }

    #[test]
    fn timing_comes_to_the_rate_asked_for_at_the_advised_sample_point() {
        for bitrate in [125_000, 250_000, 500_000, 1_000_000] {
            let timing = calc_timing(16_000_000, bitrate, 0, 50, &MIN, &MAX).unwrap();
            assert_eq!(timing.bitrate(16_000_000), bitrate, "{:?}", timing);
            assert!(timing.is_within(&MIN, &MAX), "{:?}", timing);
            assert!(
                timing.sample_point().abs_diff(sample_point_for(bitrate)) <= 50,
                "{:?}",
                timing
            );
        }
    }

    #[test]
    fn known_good_timings_come_out_the_same() {
        // A 16 MHz clock at 500 kbit/s is 16 quanta of 2 clocks, with the sample point at 13.5 or 14 of them.
        assert_eq!(
            calc_timing(16_000_000, 500_000, 875, 50, &MIN, &MAX),
            Ok(Timing {
                sjw: 1,
                prop: 0,
                phase1: 13,
                phase2: 2,
                prescaler: 2,
            })
        );
    }

    #[test]
    fn a_rate_that_divides_into_nothing_is_refused() {
        assert_eq!(
            calc_timing(16_000_000, 333_333, 0, 50, &MIN, &MAX),
            Err(CanError::InvalidTiming)
        );
        assert_eq!(
            calc_timing(16_000_000, 0, 0, 50, &MIN, &MAX),
            Err(CanError::InvalidTiming)
        );
        assert_eq!(
            calc_timing(16_000_000, 500_000, 1000, 50, &MIN, &MAX),
            Err(CanError::InvalidTiming)
        );
        // Slower than the prescaler reaches.
        assert_eq!(
            calc_timing(16_000_000, 5_000, 0, 50, &MIN, &MAX),
            Err(CanError::InvalidTiming)
        );
    }

    #[test]
    fn a_sample_point_out_of_reach_is_refused_rather_than_ignored() {
        assert_eq!(
            calc_timing(16_000_000, 1_000_000, 100, 50, &MIN, &MAX),
            Err(CanError::InvalidTiming)
        );
        assert!(calc_timing(16_000_000, 1_000_000, 750, 50, &MIN, &MAX).is_ok());
    }

    #[test]
    fn sjw_is_no_more_than_either_side_can_lend() {
        let timing = Timing {
            sjw: 3,
            prop: 0,
            phase1: 2,
            phase2: 8,
            prescaler: 1,
        };
        assert!(!timing.is_within(&MIN, &MAX));
    }

    #[test]
    fn timing_says_where_its_sample_point_is() {
        let timing = Timing {
            sjw: 1,
            prop: 2,
            phase1: 11,
            phase2: 2,
            prescaler: 2,
        };
        assert_eq!(timing.quanta(), 16);
        assert_eq!(timing.sample_point(), 875);
        assert_eq!(timing.bitrate(16_000_000), 500_000);
    }
}
