//! What a UART's asynchronous API decides, after Zephyr's `uart_rx_enable`, `uart_rx_buf_rsp`,
//! `uart_rx_disable`, `uart_tx` and `uart_tx_abort`, with the bytes and the interrupts left to the kernel.
//!
//! **Receiving** goes into buffers the caller gives, two at a time, so that there's always somewhere for
//! the next byte while the last buffer's being looked at. Starting asks for the second at once. When the
//! one in use is full it's handed back and the second is started on, asking for another; with none to go
//! to, receiving stops, and bytes left in the UART stay there for the next start, as nothing reads them.
//! What's arrived is said in pieces, as [`RxEvent::Ready`], when a buffer's full, when the line's been idle
//! for the timeout given, and when it's stopped.
//!
//! **Sending** is from one buffer at a time, handed back when the last of it has gone into the UART.

/// What receiving has to say. `B` is the caller's buffer, handed back by `Released`.
#[derive(Debug, PartialEq, Eq)]
pub enum RxEvent<B> {
    /// `len` more bytes, from `offset`, in the buffer being filled.
    Ready { offset: usize, len: usize },
    /// Somewhere to go once this buffer's full, please, with [`AsyncRx::provide`].
    BufRequest,
    /// A buffer that's done with.
    Released(B),
    /// Receiving's stopped, with every buffer handed back.
    Disabled,
    /// It stopped because of this, and `Disabled` follows.
    Stopped(RxStop),
}

/// Why receiving stopped by itself.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RxStop {
    /// The UART had no room for a byte, which is lost.
    Overrun,
    Parity,
    Framing,
    /// The line was held low for longer than a character.
    Break,
}

/// Why a request was refused.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum UartError {
    /// Already doing that, or already given a next buffer.
    Busy,
    /// Not doing that.
    NotEnabled,
    /// A buffer with no room in it.
    Invalid,
}

/// What one call has to say. A handful at most, in order.
pub struct Events<B> {
    items: [Option<RxEvent<B>>; Events::<()>::CAPACITY],
    len: usize,
}

impl<B> Events<B> {
    const CAPACITY: usize = 5;

    pub const fn new() -> Self {
        Self {
            items: [None, None, None, None, None],
            len: 0,
        }
    }

    fn push(&mut self, event: RxEvent<B>) {
        // Nothing here pushes more than four before they're taken.
        assert!(self.len < Self::CAPACITY, "more UART events than one call makes");
        self.items[self.len] = Some(event);
        self.len += 1;
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn len(&self) -> usize {
        self.len
    }
}

impl<B> Default for Events<B> {
    fn default() -> Self {
        Self::new()
    }
}

impl<B> IntoIterator for Events<B> {
    type Item = RxEvent<B>;
    type IntoIter = core::iter::Flatten<core::array::IntoIter<Option<RxEvent<B>>, 5>>;

    fn into_iter(self) -> Self::IntoIter {
        self.items.into_iter().flatten()
    }
}

/// When to say what's arrived, if a buffer isn't full.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum IdleTimeout {
    /// Only when it's full, or receiving stops.
    Never,
    /// At the end of each burst the interrupt brings.
    AtOnce,
    /// Once the line's been quiet this many microseconds after a byte.
    Micros(u32),
}

/// What the kernel should do about the idle timer, after a burst of bytes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Timer {
    /// Leave it as it is.
    Leave,
    /// Start it again, from now, for this long.
    Restart(u32),
    /// Stop it.
    Stop,
}

/// Receiving into the caller's buffers. `B` is anything that's a slice of bytes to write into.
pub struct AsyncRx<B> {
    current: Option<B>,
    next: Option<B>,
    filled: usize,
    reported: usize,
    timeout: IdleTimeout,
    /// Bytes came in this burst.
    got_bytes: bool,
}

impl<B: AsMut<[u8]>> Default for AsyncRx<B> {
    fn default() -> Self {
        Self::new()
    }
}

impl<B: AsMut<[u8]>> AsyncRx<B> {
    pub const fn new() -> Self {
        Self {
            current: None,
            next: None,
            filled: 0,
            reported: 0,
            timeout: IdleTimeout::Never,
            got_bytes: false,
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.current.is_some()
    }

    /// Starts receiving into `buf`, which asks for the next at once. The buffer's handed back
    /// with the error if it's refused.
    pub fn enable(&mut self, mut buf: B, timeout: IdleTimeout, events: &mut Events<B>) -> Result<(), (UartError, B)> {
        if self.current.is_some() {
            return Err((UartError::Busy, buf));
        }
        if buf.as_mut().is_empty() {
            return Err((UartError::Invalid, buf));
        }
        self.current = Some(buf);
        self.filled = 0;
        self.reported = 0;
        self.timeout = timeout;
        self.got_bytes = false;
        events.push(RxEvent::BufRequest);
        Ok(())
    }

    /// The answer to a [`RxEvent::BufRequest`].
    pub fn provide(&mut self, mut buf: B) -> Result<(), (UartError, B)> {
        if self.current.is_none() {
            return Err((UartError::NotEnabled, buf));
        }
        if self.next.is_some() {
            return Err((UartError::Busy, buf));
        }
        if buf.as_mut().is_empty() {
            return Err((UartError::Invalid, buf));
        }
        self.next = Some(buf);
        Ok(())
    }

    fn report(&mut self, events: &mut Events<B>) {
        if self.filled > self.reported {
            events.push(RxEvent::Ready {
                offset: self.reported,
                len: self.filled - self.reported,
            });
            self.reported = self.filled;
        }
    }

    fn release_all(&mut self, events: &mut Events<B>) {
        self.report(events);
        if let Some(buf) = self.current.take() {
            events.push(RxEvent::Released(buf));
        }
        if let Some(buf) = self.next.take() {
            events.push(RxEvent::Released(buf));
        }
        events.push(RxEvent::Disabled);
    }

    /// The buffer being filled.
    pub fn filling(&self) -> Option<&B> {
        self.current.as_ref()
    }

    /// Whether there's somewhere for a byte to go. A driver stops taking them from the UART when there
    /// isn't, which is what keeps them.
    pub fn wants_bytes(&self) -> bool {
        self.current.is_some()
    }

    /// One byte from the UART. Call only when [`AsyncRx::wants_bytes`] says so.
    pub fn receive(&mut self, byte: u8, events: &mut Events<B>) {
        let Some(buf) = self.current.as_mut() else {
            debug_assert!(false, "a byte with nowhere to go");
            return;
        };
        let room = buf.as_mut();
        room[self.filled] = byte;
        self.filled += 1;
        self.got_bytes = true;
        if self.filled < room.len() {
            return;
        }
        self.report(events);
        let full = self.current.take().expect("it's being filled");
        events.push(RxEvent::Released(full));
        self.filled = 0;
        self.reported = 0;
        match self.next.take() {
            Some(next) => {
                self.current = Some(next);
                events.push(RxEvent::BufRequest);
            }
            None => events.push(RxEvent::Disabled),
        }
    }

    /// After all the bytes the UART had for now: what to do about the idle timer, and anything to say
    /// about them now.
    pub fn end_of_burst(&mut self, events: &mut Events<B>) -> Timer {
        let got = core::mem::take(&mut self.got_bytes);
        if !self.is_enabled() {
            return Timer::Stop;
        }
        if !got {
            return Timer::Leave;
        }
        match self.timeout {
            IdleTimeout::Never => Timer::Leave,
            IdleTimeout::AtOnce => {
                self.report(events);
                Timer::Leave
            }
            // Nothing's waiting to be said if the burst ended a buffer exactly.
            IdleTimeout::Micros(_) if self.filled == self.reported => Timer::Stop,
            IdleTimeout::Micros(us) => Timer::Restart(us),
        }
    }

    /// The idle timer's gone off.
    pub fn idle(&mut self, events: &mut Events<B>) {
        if self.is_enabled() {
            self.report(events);
        }
    }

    /// Stops receiving, saying what's arrived and handing every buffer back.
    pub fn disable(&mut self, events: &mut Events<B>) -> Result<(), UartError> {
        if self.current.is_none() {
            return Err(UartError::NotEnabled);
        }
        self.release_all(events);
        Ok(())
    }

    /// The UART said something went wrong, which stops receiving.
    pub fn error(&mut self, why: RxStop, events: &mut Events<B>) {
        if self.current.is_none() {
            return;
        }
        events.push(RxEvent::Stopped(why));
        // A stop says only what's arrived, and hands back what's held, with room for four more events.
        self.report(events);
        if let Some(buf) = self.current.take() {
            events.push(RxEvent::Released(buf));
        }
        if let Some(buf) = self.next.take() {
            events.push(RxEvent::Released(buf));
        }
        events.push(RxEvent::Disabled);
    }
}

/// How sending ended.
#[derive(Debug, PartialEq, Eq)]
pub enum TxEvent<B> {
    /// All of it has gone into the UART.
    Done(B),
    /// Stopped by [`AsyncTx::abort`], with this many gone.
    Aborted { buf: B, sent: usize },
}

/// Sending from the caller's buffer.
pub struct AsyncTx<B> {
    buf: Option<B>,
    sent: usize,
}

impl<B: AsRef<[u8]>> Default for AsyncTx<B> {
    fn default() -> Self {
        Self::new()
    }
}

impl<B: AsRef<[u8]>> AsyncTx<B> {
    pub const fn new() -> Self {
        Self { buf: None, sent: 0 }
    }

    pub fn is_busy(&self) -> bool {
        self.buf.is_some()
    }

    pub fn start(&mut self, buf: B) -> Result<(), (UartError, B)> {
        if self.buf.is_some() {
            return Err((UartError::Busy, buf));
        }
        self.buf = Some(buf);
        self.sent = 0;
        Ok(())
    }

    /// Gives `fill` what's left, for it to say how much the UART took, and says if that's the end.
    pub fn fill(&mut self, fill: impl FnOnce(&[u8]) -> usize) -> Option<TxEvent<B>> {
        let buf = self.buf.as_ref()?;
        let rest = &buf.as_ref()[self.sent..];
        if !rest.is_empty() {
            let taken = fill(rest).min(rest.len());
            self.sent += taken;
        }
        if self.sent == buf.as_ref().len() {
            return self.buf.take().map(TxEvent::Done);
        }
        None
    }

    pub fn abort(&mut self) -> Option<TxEvent<B>> {
        let buf = self.buf.take()?;
        Some(TxEvent::Aborted { buf, sent: self.sent })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Rng;
    use std::collections::VecDeque;
    use std::vec;
    use std::vec::Vec;

    /// A buffer with a number, to tell which came back.
    #[derive(Debug, PartialEq, Eq)]
    struct Buf(u32, Vec<u8>);

    impl AsMut<[u8]> for Buf {
        fn as_mut(&mut self) -> &mut [u8] {
            &mut self.1
        }
    }

    fn collect(events: Events<Buf>) -> Vec<RxEvent<Buf>> {
        events.into_iter().collect()
    }

    #[test]
    fn starting_asks_for_the_next_buffer() {
        let mut rx = AsyncRx::new();
        let mut events = Events::new();
        rx.enable(Buf(0, vec![0; 4]), IdleTimeout::Never, &mut events).unwrap();
        assert_eq!(collect(events), [RxEvent::BufRequest]);
        let mut events = Events::new();
        let (error, _) = rx
            .enable(Buf(1, vec![0; 4]), IdleTimeout::Never, &mut events)
            .unwrap_err();
        assert_eq!(error, UartError::Busy);
        rx.provide(Buf(1, vec![0; 2])).unwrap();
        assert_eq!(rx.provide(Buf(2, vec![0; 2])).unwrap_err().0, UartError::Busy);
    }

    #[test]
    fn a_full_buffer_is_said_handed_back_and_swapped() {
        let mut rx = AsyncRx::new();
        rx.enable(Buf(0, vec![0; 3]), IdleTimeout::Never, &mut Events::new())
            .unwrap();
        rx.provide(Buf(1, vec![0; 3])).unwrap();
        let mut events = Events::new();
        for byte in b"abc" {
            rx.receive(*byte, &mut events);
        }
        assert_eq!(
            collect(events),
            [
                RxEvent::Ready { offset: 0, len: 3 },
                RxEvent::Released(Buf(0, b"abc".to_vec())),
                RxEvent::BufRequest
            ]
        );
        let mut events = Events::new();
        rx.receive(b'd', &mut events);
        assert!(events.is_empty());
        assert_eq!(rx.end_of_burst(&mut events), Timer::Leave);
        let mut events = Events::new();
        rx.disable(&mut events).unwrap();
        assert_eq!(
            collect(events),
            [
                RxEvent::Ready { offset: 0, len: 1 },
                RxEvent::Released(Buf(1, b"d\0\0".to_vec())),
                RxEvent::Disabled
            ]
        );
        assert_eq!(rx.disable(&mut Events::new()), Err(UartError::NotEnabled));
    }

    #[test]
    fn with_nowhere_to_go_it_stops_and_takes_no_more() {
        let mut rx = AsyncRx::new();
        rx.enable(Buf(0, vec![0; 2]), IdleTimeout::Never, &mut Events::new())
            .unwrap();
        let mut events = Events::new();
        rx.receive(1, &mut events);
        rx.receive(2, &mut events);
        assert_eq!(
            collect(events),
            [
                RxEvent::Ready { offset: 0, len: 2 },
                RxEvent::Released(Buf(0, vec![1, 2])),
                RxEvent::Disabled
            ]
        );
        assert!(!rx.wants_bytes());
        assert_eq!(rx.provide(Buf(1, vec![0])).unwrap_err().0, UartError::NotEnabled);
    }

    #[test]
    fn the_idle_timer_says_what_a_burst_left_unsaid() {
        let mut rx = AsyncRx::new();
        rx.enable(Buf(0, vec![0; 8]), IdleTimeout::Micros(500), &mut Events::new())
            .unwrap();
        let mut events = Events::new();
        assert_eq!(rx.end_of_burst(&mut events), Timer::Leave, "no bytes, nothing to time");
        rx.receive(7, &mut events);
        rx.receive(8, &mut events);
        assert_eq!(rx.end_of_burst(&mut events), Timer::Restart(500));
        assert!(events.is_empty());
        rx.idle(&mut events);
        assert_eq!(collect(events), [RxEvent::Ready { offset: 0, len: 2 }]);
        let mut events = Events::new();
        rx.idle(&mut events);
        assert!(events.is_empty(), "nothing new, nothing said");
    }

    #[test]
    fn at_once_says_it_at_the_end_of_each_burst() {
        let mut rx = AsyncRx::new();
        rx.enable(Buf(0, vec![0; 8]), IdleTimeout::AtOnce, &mut Events::new())
            .unwrap();
        let mut events = Events::new();
        rx.receive(1, &mut events);
        rx.end_of_burst(&mut events);
        rx.receive(2, &mut events);
        rx.receive(3, &mut events);
        rx.end_of_burst(&mut events);
        assert_eq!(
            collect(events),
            [
                RxEvent::Ready { offset: 0, len: 1 },
                RxEvent::Ready { offset: 1, len: 2 }
            ]
        );
    }

    #[test]
    fn an_error_stops_it_and_says_why() {
        let mut rx = AsyncRx::new();
        rx.enable(Buf(0, vec![0; 8]), IdleTimeout::Never, &mut Events::new())
            .unwrap();
        rx.provide(Buf(1, vec![0; 8])).unwrap();
        let mut events = Events::new();
        rx.receive(5, &mut events);
        rx.error(RxStop::Overrun, &mut events);
        assert_eq!(
            collect(events),
            [
                RxEvent::Stopped(RxStop::Overrun),
                RxEvent::Ready { offset: 0, len: 1 },
                RxEvent::Released(Buf(0, vec![5, 0, 0, 0, 0, 0, 0, 0])),
                RxEvent::Released(Buf(1, vec![0; 8])),
                RxEvent::Disabled
            ]
        );
    }

    #[test]
    fn empty_buffers_are_refused() {
        let mut rx = AsyncRx::new();
        assert_eq!(
            rx.enable(Buf(0, vec![]), IdleTimeout::Never, &mut Events::new())
                .unwrap_err()
                .0,
            UartError::Invalid
        );
        rx.enable(Buf(0, vec![0]), IdleTimeout::Never, &mut Events::new())
            .unwrap();
        assert_eq!(rx.provide(Buf(1, vec![])).unwrap_err().0, UartError::Invalid);
    }

    /// What a caller of the interface has seen.
    #[derive(Default)]
    struct Caller {
        /// Ids of the buffers the receiver has, in the order given.
        held: VecDeque<u32>,
        /// What's been said to be in each, by its id, in order.
        ranges: Vec<(u32, usize, usize)>,
        said: Vec<u8>,
        owed_request: bool,
        next_id: u32,
    }

    impl Caller {
        fn buffer(&mut self, rng: &mut Rng) -> Buf {
            let buf = Buf(self.next_id, vec![0; 1 + rng.pick(12)]);
            self.held.push_back(self.next_id);
            self.next_id += 1;
            buf
        }

        fn handle(&mut self, events: Events<Buf>, rx: &AsyncRx<Buf>) {
            for event in events {
                match event {
                    RxEvent::Ready { offset, len } => {
                        let filling = *self.held.front().expect("a buffer being filled");
                        self.ranges.push((filling, offset, len));
                    }
                    RxEvent::BufRequest => self.owed_request = true,
                    RxEvent::Released(buf) => {
                        assert_eq!(self.held.pop_front(), Some(buf.0), "released in the order given");
                        for &(_, offset, len) in self.ranges.iter().filter(|r| r.0 == buf.0) {
                            self.said.extend_from_slice(&buf.1[offset..offset + len]);
                        }
                    }
                    RxEvent::Disabled => {
                        assert!(!rx.is_enabled());
                        assert!(self.held.is_empty(), "everything back once it's stopped");
                        self.owed_request = false;
                    }
                    RxEvent::Stopped(_) => unreachable!(),
                }
            }
        }
    }

    /// A UART with a FIFO, bytes arriving at random, an interrupt that comes when it comes, and a
    /// caller that answers requests for buffers late or not at all. Every byte that arrives is either
    /// said, once and in order, or still in the FIFO when receiving's stopped.
    #[test]
    fn nothing_is_lost_or_said_twice_whatever_the_timing() {
        for seed in 0..500 {
            let mut rng = Rng::new(seed);
            let fifo_size = 1 + rng.pick(16);
            let mut fifo: VecDeque<u8> = VecDeque::new();
            let mut sent: Vec<u8> = Vec::new();
            let mut rx: AsyncRx<Buf> = AsyncRx::new();
            let mut caller = Caller::default();
            let mut timer_armed = false;
            let timeout = [IdleTimeout::Never, IdleTimeout::AtOnce, IdleTimeout::Micros(10)][rng.pick(3)];
            for _ in 0..400 {
                // The line: a byte arrives, and with a full FIFO it waits, as QEMU makes it.
                if rng.pick(2) == 0 && fifo.len() < fifo_size {
                    let byte = rng.next() as u8;
                    fifo.push_back(byte);
                    sent.push(byte);
                }
                // The caller: starts, answers late, or stops.
                match rng.pick(8) {
                    0 if !rx.is_enabled() => {
                        let mut events = Events::new();
                        let buf = caller.buffer(&mut rng);
                        rx.enable(buf, timeout, &mut events).unwrap();
                        caller.handle(events, &rx);
                    }
                    1 | 2 if caller.owed_request => {
                        let buf = caller.buffer(&mut rng);
                        rx.provide(buf).unwrap();
                        caller.owed_request = false;
                    }
                    3 if rx.is_enabled() && rng.pick(10) == 0 => {
                        let mut events = Events::new();
                        rx.disable(&mut events).unwrap();
                        caller.handle(events, &rx);
                    }
                    _ => {}
                }
                // The interrupt, handing events over byte by byte as the kernel does.
                if rng.pick(3) == 0 {
                    while rx.wants_bytes() {
                        let Some(byte) = fifo.pop_front() else { break };
                        let mut events = Events::new();
                        rx.receive(byte, &mut events);
                        caller.handle(events, &rx);
                    }
                    let mut events = Events::new();
                    match rx.end_of_burst(&mut events) {
                        Timer::Restart(_) => timer_armed = true,
                        Timer::Stop => timer_armed = false,
                        Timer::Leave => {}
                    }
                    caller.handle(events, &rx);
                }
                if timer_armed && rng.pick(4) == 0 {
                    timer_armed = false;
                    let mut events = Events::new();
                    rx.idle(&mut events);
                    caller.handle(events, &rx);
                }
            }
            if rx.is_enabled() {
                let mut events = Events::new();
                rx.disable(&mut events).unwrap();
                caller.handle(events, &rx);
            }
            let mut expected = caller.said.clone();
            expected.extend(fifo);
            assert_eq!(
                expected, sent,
                "seed {seed}: what was said and what's left is what came"
            );
        }
    }

    #[test]
    fn sending_goes_as_far_as_the_uart_takes_it() {
        let mut tx = AsyncTx::new();
        tx.start(b"hello".as_slice()).unwrap();
        assert_eq!(tx.start(b"x".as_slice()).unwrap_err().0, UartError::Busy);
        assert_eq!(tx.fill(|rest| rest.len().min(2)), None);
        assert_eq!(tx.fill(|_| 0), None);
        assert_eq!(tx.fill(|rest| rest.len()), Some(TxEvent::Done(b"hello".as_slice())));
        assert!(!tx.is_busy());
        tx.start(b"abc".as_slice()).unwrap();
        tx.fill(|_| 1);
        assert_eq!(
            tx.abort(),
            Some(TxEvent::Aborted {
                buf: b"abc".as_slice(),
                sent: 1
            })
        );
        assert_eq!(tx.abort(), None);
        // Nothing to send is done at once.
        tx.start(b"".as_slice()).unwrap();
        assert_eq!(
            tx.fill(|_| panic!("nothing to fill")),
            Some(TxEvent::Done(b"".as_slice()))
        );
    }
}
