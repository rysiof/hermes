//! Packet buffers, as Zephyr's `mpsc_pbuf` and `spsc_pbuf`: variable-length packets, each all in one
//! piece, in one ring of bytes. A packet is reserved, filled in place with nothing masked, and then
//! committed. Several producers can each have one on the go, as an interrupt handler may while the
//! thread it interrupted does. The consumer sees them in the order they were reserved, so it waits for
//! the oldest to be committed.
//!
//! Each packet follows a 4-byte header, with everything on a 4-byte boundary. What's left at the end of
//! the ring when a packet won't fit goes unused, with a header saying so, as a packet has to be in
//! one piece. So a packet of length L in a ring of N can need up to N, and no packet longer than
//! [`MpscPbuf::MAX_PACKET`] will ever fit.

const HEADER: usize = 4;

const fn padded(len: usize) -> usize {
    (len + 3) & !3
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    /// Reserved and being filled in.
    Reserved,
    /// Committed.
    Ready,
    /// Being read.
    Claimed,
    /// The rest of the ring, which nothing could use.
    Skip,
}

impl Kind {
    const fn to_byte(self) -> u8 {
        match self {
            Self::Reserved => 1,
            Self::Ready => 2,
            Self::Claimed => 3,
            Self::Skip => 4,
        }
    }

    const fn from_byte(byte: u8) -> Self {
        match byte {
            1 => Self::Reserved,
            2 => Self::Ready,
            3 => Self::Claimed,
            _ => Self::Skip,
        }
    }
}

/// What to do about a producer when there's no room.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    /// It's refused.
    DropNewest,
    /// The oldest packets that have been committed and aren't being read are lost, and counted.
    Overwrite,
}

/// Why a packet can't be had.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PbufError {
    /// There isn't room right now.
    NoRoom,
    /// It's bigger than the ring can ever hold.
    TooBig,
    /// That's not a packet in the state it would have to be in.
    BadTicket,
}

/// A packet being filled in. Only good on the buffer that gave it out.
#[derive(Debug, PartialEq, Eq)]
#[must_use]
pub struct Reservation {
    at: u32,
    len: u32,
}

impl Reservation {
    pub const fn len(&self) -> usize {
        self.len as usize
    }

    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }
}

/// A packet being read. Only good on the buffer that gave it out.
#[derive(Debug, PartialEq, Eq)]
#[must_use]
pub struct Claim {
    at: u32,
    len: u32,
}

impl Claim {
    pub const fn len(&self) -> usize {
        self.len as usize
    }

    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }
}

/// `N` bytes of packets, from any number of producers to one consumer.
#[derive(Clone, Debug)]
pub struct MpscPbuf<const N: usize> {
    bytes: [u8; N],
    mode: Mode,
    /// The oldest header.
    head: usize,
    /// Where the next header goes.
    tail: usize,
    /// Bytes in use from `head`, wrapping. It's the only way to tell a full ring from an empty one.
    used: usize,
    /// A packet's been given to the consumer, and not freed.
    claim: Option<usize>,
    dropped: u64,
}

impl<const N: usize> MpscPbuf<N> {
    /// The longest packet that will ever fit.
    pub const MAX_PACKET: usize = N - HEADER;

    pub const fn new(mode: Mode) -> Self {
        assert!(
            N.is_multiple_of(4) && N >= 2 * HEADER,
            "a whole number of 4-byte words, at least two"
        );
        assert!(N <= u32::MAX as usize, "offsets are 32 bits");
        Self {
            bytes: [0; N],
            mode,
            head: 0,
            tail: 0,
            used: 0,
            claim: None,
            dropped: 0,
        }
    }

    /// How many packets [`Mode::Overwrite`] has lost.
    pub const fn dropped(&self) -> u64 {
        self.dropped
    }

    /// True if nothing's in it, including anything being filled in.
    pub const fn is_empty(&self) -> bool {
        self.used == 0
    }

    fn header(&self, at: usize) -> (Kind, usize) {
        let len = u16::from_le_bytes([self.bytes[at + 2], self.bytes[at + 3]]) as usize;
        let high = self.bytes[at + 1] as usize;
        (Kind::from_byte(self.bytes[at]), high << 16 | len)
    }

    fn set_header(&mut self, at: usize, kind: Kind, len: usize) {
        self.bytes[at] = kind.to_byte();
        self.bytes[at + 1] = (len >> 16) as u8;
        self.bytes[at + 2..at + 4].copy_from_slice(&(len as u16).to_le_bytes());
    }

    fn set_kind(&mut self, at: usize, kind: Kind) {
        self.bytes[at] = kind.to_byte();
    }

    const fn cost(len: usize) -> usize {
        HEADER + padded(len)
    }

    /// Removes the record at the head, which has to be there.
    fn pop_head(&mut self) {
        let (_, len) = self.header(self.head);
        let cost = Self::cost(len);
        self.head = (self.head + cost) % N;
        self.used -= cost;
    }

    /// Whether overwriting could make room for a record of this cost. Worked out before doing it, so
    /// that a packet in use further on doesn't mean losing those before it for nothing.
    fn overwriting_would_fit(&self, cost: usize) -> bool {
        let (mut at, mut left) = (self.head, self.used);
        while self.room_needed(cost) > N - left {
            if left == 0 {
                break;
            }
            let (kind, len) = self.header(at);
            if matches!(kind, Kind::Reserved | Kind::Claimed) {
                return false;
            }
            at = (at + Self::cost(len)) % N;
            left -= Self::cost(len);
        }
        true
    }

    /// Makes more room by losing the oldest, which has to be something nobody is using.
    fn discard_oldest(&mut self) {
        let (kind, _) = self.header(self.head);
        if kind == Kind::Ready {
            self.dropped += 1;
        }
        self.pop_head();
    }

    /// Where a record costing this much can go right now, as the room it would take from where the
    /// tail is: all of it, or also what's left before the end of the ring.
    fn room_needed(&self, cost: usize) -> usize {
        let to_end = N - self.tail;
        if cost <= to_end { cost } else { to_end + cost }
    }

    /// Reserves room for a packet of `len` bytes, to fill in by [`MpscPbuf::payload`]. It's not seen
    /// by the consumer until [`MpscPbuf::commit`], and nor is anything reserved after it.
    pub fn reserve(&mut self, len: usize) -> Result<Reservation, PbufError> {
        if len > Self::MAX_PACKET || len > 0x00ff_ffff {
            return Err(PbufError::TooBig);
        }
        let cost = Self::cost(len);
        // With the ring empty, it can be moved back to the start.
        if self.used == 0 {
            self.head = 0;
            self.tail = 0;
        }
        if self.room_needed(cost) > N - self.used {
            if self.mode == Mode::DropNewest || !self.overwriting_would_fit(cost) {
                return Err(PbufError::NoRoom);
            }
            while self.used > 0 && self.room_needed(cost) > N - self.used {
                self.discard_oldest();
            }
            if self.used == 0 {
                self.head = 0;
                self.tail = 0;
            }
        }
        if cost > N - self.tail {
            let rest = N - self.tail;
            self.set_header(self.tail, Kind::Skip, rest - HEADER);
            self.used += rest;
            self.tail = 0;
        }
        let at = self.tail;
        self.set_header(at, Kind::Reserved, len);
        self.tail = (at + cost) % N;
        self.used += cost;
        Ok(Reservation {
            at: at as u32,
            len: len as u32,
        })
    }

    /// The memory of a packet being filled in.
    pub fn payload(&mut self, reservation: &Reservation) -> &mut [u8] {
        let start = reservation.at as usize + HEADER;
        &mut self.bytes[start..start + reservation.len()]
    }

    /// Hands a packet over to the consumer, when it's got that far.
    pub fn commit(&mut self, reservation: Reservation) {
        self.set_kind(reservation.at as usize, Kind::Ready);
    }

    /// Gives up a reservation. It leaves no packet, though its room only comes back when the ones
    /// before it have gone too.
    pub fn cancel(&mut self, reservation: Reservation) {
        let at = reservation.at as usize;
        let (_, len) = self.header(at);
        self.set_header(at, Kind::Skip, len);
    }

    /// Reserves, copies and commits, all in one.
    pub fn write(&mut self, data: &[u8]) -> Result<(), PbufError> {
        let reservation = self.reserve(data.len())?;
        self.payload(&reservation).copy_from_slice(data);
        self.commit(reservation);
        Ok(())
    }

    /// Takes the oldest packet for reading, if it's been committed. It's kept safe from
    /// [`Mode::Overwrite`] until [`MpscPbuf::free`]. There's one consumer, with one packet at a time,
    /// so this is `None` until the last one's been freed.
    pub fn claim(&mut self) -> Option<Claim> {
        if self.claim.is_some() {
            return None;
        }
        while self.used > 0 {
            let (kind, len) = self.header(self.head);
            match kind {
                Kind::Skip => self.pop_head(),
                Kind::Ready => {
                    self.set_kind(self.head, Kind::Claimed);
                    self.claim = Some(self.head);
                    return Some(Claim {
                        at: self.head as u32,
                        len: len as u32,
                    });
                }
                Kind::Reserved | Kind::Claimed => return None,
            }
        }
        None
    }

    /// The contents of a claimed packet.
    pub fn read(&self, claim: &Claim) -> &[u8] {
        let start = claim.at as usize + HEADER;
        &self.bytes[start..start + claim.len()]
    }

    /// Finishes with a claimed packet, whose room can then be used again.
    pub fn free(&mut self, claim: Claim) -> Result<(), PbufError> {
        if self.claim != Some(claim.at as usize) {
            return Err(PbufError::BadTicket);
        }
        self.claim = None;
        self.pop_head();
        Ok(())
    }

    /// Copies out the oldest packet, if it's been committed, and removes it. A packet that won't fit
    /// `out` stays where it is.
    pub fn read_into(&mut self, out: &mut [u8]) -> Result<Option<usize>, usize> {
        let Some(claim) = self.claim() else {
            return Ok(None);
        };
        let len = claim.len();
        if len > out.len() {
            self.set_kind(claim.at as usize, Kind::Ready);
            self.claim = None;
            return Err(len);
        }
        out[..len].copy_from_slice(self.read(&claim));
        let freed = self.free(claim);
        debug_assert!(freed.is_ok());
        Ok(Some(len))
    }
}

/// `N` bytes of packets from one producer to one consumer: an [`MpscPbuf`] with only one reservation
/// allowed at a time, and which never overwrites.
#[derive(Clone, Debug)]
pub struct SpscPbuf<const N: usize> {
    inner: MpscPbuf<N>,
    reserved: bool,
}

impl<const N: usize> SpscPbuf<N> {
    pub const MAX_PACKET: usize = MpscPbuf::<N>::MAX_PACKET;

    pub const fn new() -> Self {
        Self {
            inner: MpscPbuf::new(Mode::DropNewest),
            reserved: false,
        }
    }

    pub const fn is_empty(&self) -> bool {
        self.inner.is_empty()
    }

    /// Reserves room for a packet, or says why not, including if the last one's still being filled in.
    pub fn reserve(&mut self, len: usize) -> Result<Reservation, PbufError> {
        if self.reserved {
            return Err(PbufError::BadTicket);
        }
        let reservation = self.inner.reserve(len)?;
        self.reserved = true;
        Ok(reservation)
    }

    pub fn payload(&mut self, reservation: &Reservation) -> &mut [u8] {
        self.inner.payload(reservation)
    }

    pub fn commit(&mut self, reservation: Reservation) {
        self.inner.commit(reservation);
        self.reserved = false;
    }

    pub fn write(&mut self, data: &[u8]) -> Result<(), PbufError> {
        if self.reserved {
            return Err(PbufError::BadTicket);
        }
        self.inner.write(data)
    }

    pub fn claim(&mut self) -> Option<Claim> {
        self.inner.claim()
    }

    pub fn read(&self, claim: &Claim) -> &[u8] {
        self.inner.read(claim)
    }

    pub fn free(&mut self, claim: Claim) -> Result<(), PbufError> {
        self.inner.free(claim)
    }

    pub fn read_into(&mut self, out: &mut [u8]) -> Result<Option<usize>, usize> {
        self.inner.read_into(out)
    }
}

impl<const N: usize> Default for SpscPbuf<N> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Rng;
    use std::collections::VecDeque;
    use std::vec;
    use std::vec::Vec;

    #[test]
    fn packets_come_out_as_they_went_in() {
        let mut buffer = MpscPbuf::<32>::new(Mode::DropNewest);
        buffer.write(&[1, 2, 3]).unwrap();
        buffer.write(&[]).unwrap();
        buffer.write(&[4]).unwrap();
        let mut out = [0; 8];
        assert_eq!(buffer.read_into(&mut out), Ok(Some(3)));
        assert_eq!(out[..3], [1, 2, 3]);
        assert_eq!(buffer.read_into(&mut out), Ok(Some(0)));
        assert_eq!(buffer.read_into(&mut out), Ok(Some(1)));
        assert_eq!(out[0], 4);
        assert_eq!(buffer.read_into(&mut out), Ok(None));
        assert!(buffer.is_empty());
    }

    #[test]
    fn a_packet_is_all_in_one_piece_and_room_left_at_the_end_goes_unused() {
        let mut buffer = MpscPbuf::<32>::new(Mode::DropNewest);
        // 4 + 12 twice takes all but nothing.
        buffer.write(&[1; 12]).unwrap();
        buffer.write(&[2; 4]).unwrap();
        let mut out = [0; 16];
        assert_eq!(buffer.read_into(&mut out), Ok(Some(12)));
        // 8 left at the end, and 16 at the start. This needs 12, which doesn't fit at the end.
        buffer.write(&[3; 8]).unwrap();
        assert_eq!(buffer.read_into(&mut out), Ok(Some(4)));
        assert_eq!(out[..4], [2; 4]);
        let claim = buffer.claim().unwrap();
        assert_eq!(buffer.read(&claim), [3; 8]);
        buffer.free(claim).unwrap();
        assert!(buffer.is_empty());
    }

    #[test]
    fn the_biggest_packet_fits_only_when_empty() {
        assert_eq!(MpscPbuf::<32>::MAX_PACKET, 28);
        let mut buffer = MpscPbuf::<32>::new(Mode::DropNewest);
        assert_eq!(buffer.reserve(29), Err(PbufError::TooBig));
        // Moved along by a packet, then empty, it goes back to the start rather than wasting that.
        buffer.write(&[1; 8]).unwrap();
        assert_eq!(buffer.read_into(&mut [0; 8]), Ok(Some(8)));
        buffer.write(&[2; 28]).unwrap();
        assert_eq!(buffer.write(&[]), Err(PbufError::NoRoom));
        assert_eq!(buffer.read_into(&mut [0; 28]), Ok(Some(28)));
    }

    #[test]
    fn the_oldest_has_to_be_committed_first() {
        let mut buffer = MpscPbuf::<64>::new(Mode::DropNewest);
        let first = buffer.reserve(4).unwrap();
        // An interrupt handler comes along, and has its own go.
        let second = buffer.reserve(4).unwrap();
        buffer.payload(&second).copy_from_slice(&[2; 4]);
        buffer.commit(second);
        assert_eq!(buffer.claim(), None);
        buffer.payload(&first).copy_from_slice(&[1; 4]);
        buffer.commit(first);
        let mut out = [0; 4];
        assert_eq!(buffer.read_into(&mut out), Ok(Some(4)));
        assert_eq!(out, [1; 4]);
        assert_eq!(buffer.read_into(&mut out), Ok(Some(4)));
        assert_eq!(out, [2; 4]);
    }

    #[test]
    fn a_cancelled_reservation_leaves_nothing() {
        let mut buffer = MpscPbuf::<64>::new(Mode::DropNewest);
        let first = buffer.reserve(4).unwrap();
        buffer.write(&[2; 4]).unwrap();
        buffer.cancel(first);
        let mut out = [0; 4];
        assert_eq!(buffer.read_into(&mut out), Ok(Some(4)));
        assert_eq!(out, [2; 4]);
        assert!(buffer.is_empty());
    }

    #[test]
    fn one_claim_at_a_time_and_it_must_be_that_one() {
        let mut buffer = MpscPbuf::<64>::new(Mode::DropNewest);
        buffer.write(&[1]).unwrap();
        buffer.write(&[2]).unwrap();
        let claim = buffer.claim().unwrap();
        assert_eq!(buffer.claim(), None);
        assert_eq!(buffer.read_into(&mut [0; 4]), Ok(None));
        buffer.free(claim).unwrap();
        let claim = buffer.claim().unwrap();
        assert_eq!(buffer.read(&claim), [2]);
        let wrong = Claim { at: 60, len: 0 };
        assert_eq!(buffer.free(wrong), Err(PbufError::BadTicket));
        buffer.free(claim).unwrap();
    }

    #[test]
    fn a_packet_too_long_for_what_was_offered_stays_there() {
        let mut buffer = MpscPbuf::<64>::new(Mode::DropNewest);
        buffer.write(&[1, 2, 3]).unwrap();
        assert_eq!(buffer.read_into(&mut [0; 2]), Err(3));
        assert_eq!(buffer.read_into(&mut [0; 3]), Ok(Some(3)));
    }

    #[test]
    fn overwriting_loses_the_oldest_and_counts_them() {
        let mut buffer = MpscPbuf::<32>::new(Mode::Overwrite);
        for i in 0..5u8 {
            buffer.write(&[i; 4]).unwrap();
        }
        assert_eq!(buffer.dropped(), 1);
        let mut out = [0; 4];
        for i in 1..5u8 {
            assert_eq!(buffer.read_into(&mut out), Ok(Some(4)));
            assert_eq!(out, [i; 4]);
        }
    }

    #[test]
    fn overwriting_stops_at_what_is_in_use() {
        let mut buffer = MpscPbuf::<32>::new(Mode::Overwrite);
        buffer.write(&[1; 4]).unwrap();
        buffer.write(&[2; 4]).unwrap();
        let claim = buffer.claim().unwrap();
        // A packet being read can't go, or anything after it, as they're in order.
        assert_eq!(buffer.write(&[3; 24]), Err(PbufError::NoRoom));
        assert_eq!(buffer.read(&claim), [1; 4]);
        buffer.free(claim).unwrap();
        // Nor can one being filled in.
        let mut buffer = MpscPbuf::<32>::new(Mode::Overwrite);
        let filling = buffer.reserve(4).unwrap();
        buffer.write(&[2; 4]).unwrap();
        assert_eq!(buffer.write(&[3; 24]), Err(PbufError::NoRoom));
        buffer.commit(filling);
    }

    #[test]
    fn a_refused_overwrite_loses_nothing() {
        let mut buffer = MpscPbuf::<32>::new(Mode::Overwrite);
        buffer.write(&[1; 4]).unwrap();
        let filling = buffer.reserve(4).unwrap();
        buffer.write(&[2; 4]).unwrap();
        // Losing the first wouldn't be enough, as the one being filled in can't go.
        assert_eq!(buffer.write(&[3; 16]), Err(PbufError::NoRoom));
        assert_eq!(buffer.dropped(), 0);
        buffer.commit(filling);
        let mut out = [0; 4];
        assert_eq!(buffer.read_into(&mut out), Ok(Some(4)));
        assert_eq!(out, [1; 4]);
    }

    #[test]
    fn single_producer_has_one_on_the_go() {
        let mut buffer = SpscPbuf::<32>::new();
        let filling = buffer.reserve(2).unwrap();
        assert_eq!(buffer.reserve(2), Err(PbufError::BadTicket));
        assert_eq!(buffer.write(&[1]), Err(PbufError::BadTicket));
        buffer.payload(&filling).copy_from_slice(&[7, 8]);
        assert_eq!(buffer.claim(), None);
        buffer.commit(filling);
        let claim = buffer.claim().unwrap();
        assert_eq!(buffer.read(&claim), [7, 8]);
        buffer.free(claim).unwrap();
        buffer.write(&[9]).unwrap();
        let mut out = [0; 1];
        assert_eq!(buffer.read_into(&mut out), Ok(Some(1)));
        assert_eq!(out, [9]);
        assert!(buffer.is_empty());
    }

    /// What the model holds for each record, in order.
    #[derive(Clone, PartialEq, Debug)]
    enum Modelled {
        Filling(u32),
        Ready(Vec<u8>),
        Cancelled,
    }

    fn run_against_model(seed: u64, mode: Mode) {
        const N: usize = 64;
        let mut rng = Rng::new(seed);
        let mut buffer = MpscPbuf::<N>::new(mode);
        let mut model: VecDeque<Modelled> = VecDeque::new();
        let mut filling: Vec<(u32, Reservation, Vec<u8>)> = Vec::new();
        let mut held: Option<(Claim, Vec<u8>)> = None;
        let mut lost = 0;
        let mut next_ticket = 0;
        let mut stamp = 0u8;
        for _ in 0..4000 {
            match rng.below(6) {
                0 | 1 => {
                    let limit = if rng.below(4) == 0 { 40 } else { 12 };
                    let len = rng.below(limit) as usize;
                    let before = buffer.dropped();
                    match buffer.reserve(len) {
                        Ok(reservation) => {
                            let data: Vec<u8> = (0..len)
                                .map(|_| {
                                    stamp = stamp.wrapping_add(1);
                                    stamp
                                })
                                .collect();
                            buffer.payload(&reservation).copy_from_slice(&data);
                            model.push_back(Modelled::Filling(next_ticket));
                            filling.push((next_ticket, reservation, data));
                            next_ticket += 1;
                        }
                        Err(error) => {
                            assert_eq!(error, PbufError::NoRoom);
                            assert_eq!(buffer.dropped(), before, "lost packets, and for nothing");
                        }
                    }
                    // Whatever it overwrote was the oldest committed, with nothing in use before it.
                    let mut gone = buffer.dropped() - before;
                    while gone > 0 {
                        match model.pop_front() {
                            Some(Modelled::Ready(_)) => {
                                gone -= 1;
                                lost += 1;
                            }
                            Some(Modelled::Cancelled) => {}
                            other => panic!("overwrote {:?}", other),
                        }
                    }
                }
                2 if !filling.is_empty() => {
                    let at = rng.below(filling.len() as u64) as usize;
                    let (ticket, reservation, data) = filling.remove(at);
                    buffer.commit(reservation);
                    let place = model.iter_mut().find(|m| **m == Modelled::Filling(ticket)).unwrap();
                    *place = Modelled::Ready(data);
                }
                3 if !filling.is_empty() && rng.below(4) == 0 => {
                    let at = rng.below(filling.len() as u64) as usize;
                    let (ticket, reservation, _) = filling.remove(at);
                    buffer.cancel(reservation);
                    let place = model.iter_mut().find(|m| **m == Modelled::Filling(ticket)).unwrap();
                    *place = Modelled::Cancelled;
                }
                3 | 4 => {
                    if held.is_none() {
                        while model.front() == Some(&Modelled::Cancelled) {
                            model.pop_front();
                        }
                        let claim = buffer.claim();
                        match model.front() {
                            Some(Modelled::Ready(data)) => {
                                let claim = claim.expect("the oldest is ready");
                                assert_eq!(buffer.read(&claim), &data[..]);
                                held = Some((claim, data.clone()));
                            }
                            _ => assert_eq!(claim, None),
                        }
                    }
                }
                _ => {
                    if let Some((claim, data)) = held.take() {
                        assert_eq!(buffer.read(&claim), &data[..]);
                        assert_eq!(buffer.free(claim), Ok(()));
                        assert_eq!(model.pop_front(), Some(Modelled::Ready(data)));
                    }
                }
            }
            assert_eq!(buffer.dropped(), lost);
            // The headers and contents are all inside the ring, however it's gone.
            assert!(buffer.used <= N);
            assert_eq!(buffer.head % 4, 0);
            assert_eq!(buffer.tail % 4, 0);
            assert_eq!((buffer.head + buffer.used) % N, buffer.tail);
        }
        // Everything still in there comes out, in order, once it's all been dealt with.
        for (ticket, reservation, data) in filling {
            buffer.commit(reservation);
            let place = model.iter_mut().find(|m| **m == Modelled::Filling(ticket)).unwrap();
            *place = Modelled::Ready(data);
        }
        if let Some((claim, data)) = held {
            assert_eq!(buffer.free(claim), Ok(()));
            assert_eq!(model.pop_front(), Some(Modelled::Ready(data)));
        }
        let mut out = vec![0; N];
        for wanted in model {
            if let Modelled::Ready(data) = wanted {
                let len = buffer.read_into(&mut out).unwrap().unwrap();
                assert_eq!(out[..len], data[..]);
            }
        }
        assert_eq!(buffer.read_into(&mut out), Ok(None));
        assert!(buffer.is_empty());
    }

    #[test]
    fn matches_a_model_under_random_operations() {
        for seed in 0..100 {
            run_against_model(seed, Mode::DropNewest);
        }
    }

    #[test]
    fn overwriting_matches_a_model_under_random_operations() {
        for seed in 0..100 {
            run_against_model(seed, Mode::Overwrite);
        }
    }

    #[test]
    fn single_producer_matches_a_deque() {
        for seed in 0..100 {
            let mut rng = Rng::new(seed);
            let mut buffer = SpscPbuf::<48>::new();
            let mut model: VecDeque<Vec<u8>> = VecDeque::new();
            let mut stamp = 0u8;
            for _ in 0..4000 {
                if rng.below(2) == 0 {
                    let data: Vec<u8> = (0..rng.below(20))
                        .map(|_| {
                            stamp = stamp.wrapping_add(1);
                            stamp
                        })
                        .collect();
                    if buffer.write(&data).is_ok() {
                        model.push_back(data);
                    }
                } else {
                    let mut out = [0; 48];
                    match buffer.read_into(&mut out).unwrap() {
                        Some(len) => assert_eq!(out[..len], model.pop_front().unwrap()[..]),
                        None => assert!(model.is_empty()),
                    }
                }
            }
        }
    }
}
