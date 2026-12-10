//! A TCP connection: RFC 9293's state machine, with RFC 6298's retransmission timer, RFC 5681's and
//! RFC 6582's congestion control, and RFC 5961's defences against blind resets. It knows nothing of
//! addresses, checksums, clocks or devices: segments and the time come in, and it says what to send.
//!
//! Sending is a look and then a commit, so that a device with no room costs nothing: [`Tcb::next_segment`]
//! says what would go next, without changing anything, and [`Tcb::segment_sent`] says that it went.
//!
//! The send buffer holds all that hasn't been acknowledged, starting at `snd_una`, so retransmission
//! needs nothing else. Going back after a timeout just moves `snd_nxt` back: `snd_max` remembers how far
//! it has been, as an acknowledgment up to there is still fine.
//!
//! Selective acknowledgments, window scaling, timestamps and keepalive aren't here: see §7.27 of the
//! design. So windows stop at 64 KiB, and a loss costs a go-back rather than one segment.

use super::wire::{TCP_ACK, TCP_FIN, TCP_PSH, TCP_RST, TCP_SYN, Tcp};

/// RFC 6298, except that a shorter minimum than its 1 s is usual now, and retransmitting a little too
/// soon costs little compared with stalling for a second on a local link.
pub const INITIAL_RTO_MS: u64 = 1000;
pub const MIN_RTO_MS: u64 = 200;
pub const MAX_RTO_MS: u64 = 60_000;
/// How many times a segment is sent again before the connection is given up on: `NET_TCP_RETRY_COUNT`.
pub const MAX_RETRIES: u8 = 9;
pub const MAX_SYN_RETRIES: u8 = 5;
/// Fewer for a half-open connection someone else started, as those are what a flood is made of.
pub const MAX_SYN_ACK_RETRIES: u8 = 3;
pub const DELAYED_ACK_MS: u64 = 40;
/// How long TIME-WAIT lasts: `NET_TCP_TIME_WAIT_DELAY`. Not 2 MSL, as on a small system a connection
/// held for four minutes after it's closed is memory it doesn't have. A delayed copy of an old segment
/// is still rejected by being out of window, unless the new connection has the same four-tuple.
pub const TIME_WAIT_MS: u64 = 1500;
/// How long something closed by its owner may hang on, whatever the far end does.
pub const ORPHAN_MS: u64 = 60_000;
/// RFC 9293: what to assume with no option, for each version of IP.
pub const DEFAULT_MSS_V4: u16 = 536;
pub const DEFAULT_MSS_V6: u16 = 1220;
/// No smaller than this, whatever's asked for. An option of 1 would have a buffer go out in single
/// bytes, each with a whole set of headers, which is an attack rather than a request.
pub const MIN_PEER_MSS: u16 = 128;
const MAX_OUT_OF_ORDER: usize = 4;

/// `a` comes before `b`, in sequence space.
pub fn seq_lt(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) < 0
}

pub fn seq_le(a: u32, b: u32) -> bool {
    !seq_lt(b, a)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State {
    Closed,
    Listen,
    SynSent,
    SynReceived,
    Established,
    FinWait1,
    FinWait2,
    CloseWait,
    Closing,
    LastAck,
    TimeWait,
}

/// What's gone wrong with a connection, or why a call can't do what's asked.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TcpError {
    /// Nothing to read, or no room to write, right now.
    WouldBlock,
    /// It isn't connected, or this end has said it's finished sending.
    NotConnected,
    /// The far end said no to connecting.
    Refused,
    /// The far end reset it.
    Reset,
    /// The far end stopped answering.
    TimedOut,
}

/// A segment to send. The data, if any, comes from [`Tcb::write_data`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Segment {
    pub seq: u32,
    pub ack: u32,
    pub flags: u8,
    pub window: u16,
    pub mss: Option<u16>,
    /// Where it starts in the send buffer, and how much.
    pub data_offset: usize,
    pub data_len: usize,
}

impl Segment {
    fn sequence_length(&self) -> u32 {
        self.data_len as u32 + u32::from(self.flags & TCP_SYN != 0) + u32::from(self.flags & TCP_FIN != 0)
    }
}

/// A reset for the stack to send, as something no connection should answer any other way.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Reset {
    pub seq: u32,
    /// With its ACK flag set to this, or not.
    pub ack: Option<u32>,
}

/// What to say to a segment that nothing's listening for: RFC 9293 §3.10.7.1. Never to a reset.
pub fn reset_for(segment: &Tcp<'_>) -> Option<Reset> {
    if segment.has(TCP_RST) {
        return None;
    }
    if segment.has(TCP_ACK) {
        Some(Reset {
            seq: segment.ack,
            ack: None,
        })
    } else {
        let length = segment.payload.len() as u32 + u32::from(segment.has(TCP_SYN)) + u32::from(segment.has(TCP_FIN));
        Some(Reset {
            seq: 0,
            ack: Some(segment.seq.wrapping_add(length)),
        })
    }
}

#[derive(Clone, Copy, Debug)]
struct SendRing<const N: usize> {
    data: [u8; N],
    start: usize,
    len: usize,
}

impl<const N: usize> SendRing<N> {
    const fn new() -> Self {
        Self {
            data: [0; N],
            start: 0,
            len: 0,
        }
    }

    fn push(&mut self, data: &[u8]) -> usize {
        let count = data.len().min(N - self.len);
        let mut at = (self.start + self.len) % N.max(1);
        for &byte in &data[..count] {
            self.data[at] = byte;
            at = (at + 1) % N;
        }
        self.len += count;
        count
    }

    fn drop_front(&mut self, count: usize) {
        let count = count.min(self.len);
        self.start = (self.start + count) % N.max(1);
        self.len -= count;
    }

    fn copy_out(&self, offset: usize, out: &mut [u8]) {
        let mut at = (self.start + offset) % N.max(1);
        for byte in out {
            *byte = self.data[at];
            at = (at + 1) % N;
        }
    }
}

/// What's been received: bytes in order at the front, and then what's arrived ahead of them.
#[derive(Clone, Copy, Debug)]
struct RecvRing<const N: usize> {
    data: [u8; N],
    start: usize,
    len: usize,
    /// What's arrived ahead, as offsets from the end of what's in order, sorted and with gaps between.
    ahead: [(u32, u32); MAX_OUT_OF_ORDER],
    ahead_count: usize,
}

impl<const N: usize> RecvRing<N> {
    const fn new() -> Self {
        Self {
            data: [0; N],
            start: 0,
            len: 0,
            ahead: [(0, 0); MAX_OUT_OF_ORDER],
            ahead_count: 0,
        }
    }

    fn window(&self) -> usize {
        N - self.len
    }

    /// Puts in data that starts `offset` past the end of what's in order, all within the window, and
    /// says how much that moved what's in order on by. What doesn't fit among what's kept is forgotten,
    /// as the far end will send it again.
    fn insert(&mut self, offset: usize, data: &[u8]) -> usize {
        if data.is_empty() {
            return 0;
        }
        let (from, to) = (offset as u32, (offset + data.len()) as u32);
        if !self.note_ahead(from, to) {
            return 0;
        }
        let mut at = (self.start + self.len + offset) % N;
        for &byte in data {
            self.data[at] = byte;
            at = (at + 1) % N;
        }
        if self.ahead_count > 0 && self.ahead[0].0 == 0 {
            let moved = self.ahead[0].1;
            self.ahead.copy_within(1..self.ahead_count, 0);
            self.ahead_count -= 1;
            for range in &mut self.ahead[..self.ahead_count] {
                range.0 -= moved;
                range.1 -= moved;
            }
            self.len += moved as usize;
            moved as usize
        } else {
            0
        }
    }

    /// Adds a range to what's known to have arrived, or says there's no room for it. Overlapping data
    /// is written over itself: if the far end sends different bytes for the same place, the latest
    /// wins, and only a far end that isn't a conforming TCP would notice.
    fn note_ahead(&mut self, from: u32, to: u32) -> bool {
        let mut first = 0;
        while first < self.ahead_count && self.ahead[first].1 < from {
            first += 1;
        }
        let mut last = first;
        let (mut merged_from, mut merged_to) = (from, to);
        while last < self.ahead_count && self.ahead[last].0 <= to {
            merged_from = merged_from.min(self.ahead[last].0);
            merged_to = merged_to.max(self.ahead[last].1);
            last += 1;
        }
        if first == last {
            if self.ahead_count == MAX_OUT_OF_ORDER {
                // What's furthest ahead is what's least use. If it's this, it isn't kept. If not, it's
                // what goes, as a segment that would fill the first gap has to be taken whatever
                // else has come, or a connection could stop for good with its next byte being refused.
                if first == MAX_OUT_OF_ORDER {
                    return false;
                }
                self.ahead_count -= 1;
            }
            self.ahead.copy_within(first..self.ahead_count, first + 1);
            self.ahead_count += 1;
        } else {
            self.ahead.copy_within(last..self.ahead_count, first + 1);
            self.ahead_count -= last - first - 1;
        }
        self.ahead[first] = (merged_from, merged_to);
        true
    }

    fn pop(&mut self, out: &mut [u8]) -> usize {
        let count = out.len().min(self.len);
        let mut at = self.start;
        for byte in &mut out[..count] {
            *byte = self.data[at];
            at = (at + 1) % N;
        }
        self.start = at % N.max(1);
        self.len -= count;
        count
    }
}

/// One connection, with its buffers: `TX` bytes for what's been sent and not yet acknowledged and what's
/// waiting to go, and `RX` for what's arrived and not yet read. Neither can usefully be over 64 KiB.
#[derive(Clone, Copy, Debug)]
pub struct Tcb<const TX: usize, const RX: usize> {
    state: State,
    error: Option<TcpError>,
    tx: SendRing<TX>,
    rx: RecvRing<RX>,
    iss: u32,
    snd_una: u32,
    snd_nxt: u32,
    snd_max: u32,
    snd_wnd: u32,
    snd_wl1: u32,
    snd_wl2: u32,
    rcv_nxt: u32,
    /// The sequence number after our FIN, once it's been sent.
    fin_end: Option<u32>,
    /// Where the far end's FIN goes, once it's seen, even if data's still missing before it.
    fin_seq: Option<u32>,
    /// Its data's all been read up to here: nothing more will ever come.
    end_of_stream: bool,
    mss: u16,
    our_mss: u16,
    cwnd: u32,
    ssthresh: u32,
    dup_acks: u8,
    /// During fast recovery, the point at which it ends.
    recover: Option<u32>,
    fast_retransmit: bool,
    srtt: Option<u64>,
    rttvar: u64,
    rto: u64,
    /// The sequence number being timed, and when it went.
    timing: Option<(u32, u64)>,
    retries: u8,
    rto_deadline: Option<u64>,
    ack_now: bool,
    ack_deadline: Option<u64>,
    unacked_bytes: u32,
    persist_deadline: Option<u64>,
    persist_backoff: u64,
    probe_now: bool,
    /// A byte has gone past the window to see if it's opened, which `snd_max` doesn't count, as it
    /// isn't to be retransmitted: if it's not taken up, it's only another probe that's needed.
    probing: bool,
    time_wait_until: u64,
    orphan_until: Option<u64>,
    nodelay: bool,
    rst_pending: bool,
    last_window: u16,
}

impl<const TX: usize, const RX: usize> Tcb<TX, RX> {
    pub const fn new() -> Self {
        Self {
            state: State::Closed,
            error: None,
            tx: SendRing::new(),
            rx: RecvRing::new(),
            iss: 0,
            snd_una: 0,
            snd_nxt: 0,
            snd_max: 0,
            snd_wnd: 0,
            snd_wl1: 0,
            snd_wl2: 0,
            rcv_nxt: 0,
            fin_end: None,
            fin_seq: None,
            end_of_stream: false,
            mss: DEFAULT_MSS_V4,
            our_mss: DEFAULT_MSS_V4,
            cwnd: 0,
            ssthresh: 0,
            dup_acks: 0,
            recover: None,
            fast_retransmit: false,
            srtt: None,
            rttvar: 0,
            rto: INITIAL_RTO_MS,
            timing: None,
            retries: 0,
            rto_deadline: None,
            ack_now: false,
            ack_deadline: None,
            unacked_bytes: 0,
            persist_deadline: None,
            persist_backoff: 0,
            probe_now: false,
            probing: false,
            time_wait_until: 0,
            orphan_until: None,
            nodelay: false,
            rst_pending: false,
            last_window: 0,
        }
    }

    /// Back as new, to be used for another connection. Only needs to touch what isn't the buffers.
    pub fn reset(&mut self) {
        self.state = State::Closed;
        self.error = None;
        self.tx.start = 0;
        self.tx.len = 0;
        self.rx.start = 0;
        self.rx.len = 0;
        self.rx.ahead_count = 0;
        self.fin_end = None;
        self.fin_seq = None;
        self.end_of_stream = false;
        self.dup_acks = 0;
        self.recover = None;
        self.fast_retransmit = false;
        self.srtt = None;
        self.rttvar = 0;
        self.rto = INITIAL_RTO_MS;
        self.timing = None;
        self.retries = 0;
        self.rto_deadline = None;
        self.ack_now = false;
        self.ack_deadline = None;
        self.unacked_bytes = 0;
        self.persist_deadline = None;
        self.persist_backoff = 0;
        self.probe_now = false;
        self.probing = false;
        self.orphan_until = None;
        self.nodelay = false;
        self.rst_pending = false;
    }

    pub fn state(&self) -> State {
        self.state
    }

    pub fn error(&self) -> Option<TcpError> {
        self.error
    }

    pub fn set_nodelay(&mut self, nodelay: bool) {
        self.nodelay = nodelay;
    }

    /// Starts listening. Connections come from [`Tcb::accept_syn`] on another one of these.
    pub fn listen(&mut self) {
        self.state = State::Listen;
    }

    fn initial_send(&mut self, iss: u32) {
        self.iss = iss;
        self.snd_una = iss;
        self.snd_nxt = iss;
        self.snd_max = iss;
        self.cwnd = 0;
        self.ssthresh = 0xffff;
    }

    /// Starts connecting: a SYN goes next.
    pub fn connect(&mut self, iss: u32, our_mss: u16) {
        self.initial_send(iss);
        self.our_mss = our_mss;
        self.mss = our_mss;
        self.snd_wnd = 1;
        self.state = State::SynSent;
    }

    /// Takes in a SYN that arrived for a listener, so that this one is the new connection.
    pub fn accept_syn(&mut self, syn: &Tcp<'_>, iss: u32, our_mss: u16, default_mss: u16, now: u64) {
        self.initial_send(iss);
        self.our_mss = our_mss;
        self.mss = Self::peer_mss(syn.mss.unwrap_or(default_mss), our_mss);
        self.rcv_nxt = syn.seq.wrapping_add(1);
        self.snd_wnd = u32::from(syn.window);
        self.snd_wl1 = syn.seq;
        self.snd_wl2 = iss;
        self.state = State::SynReceived;
        self.rto_deadline = Some(now + self.rto);
    }

    /// The path to the far end takes no more than `mss` bytes a segment, as an ICMP error has said (RFC 1191,
    /// RFC 8201): what's sent from now on is no bigger, and what's in flight, which was, and lost, goes again
    /// at once. Never below 88 bytes, IPv4's least, and only ever lower.
    pub fn path_mtu_lowered(&mut self, mss: u16) {
        let mss = mss.max(MIN_PEER_MSS);
        if mss >= self.mss {
            return;
        }
        self.mss = mss;
        // So that a SYN-ACK still to come, offering more, can't undo it.
        self.our_mss = self.our_mss.min(mss);
        self.snd_nxt = self.snd_una;
        self.timing = None;
    }

    /// Whether `seq` is of what's been sent and not yet acknowledged.
    pub fn has_in_flight(&self, seq: u32) -> bool {
        seq_le(self.snd_una, seq) && seq_lt(seq, self.snd_max)
    }

    /// The most a segment carries.
    pub fn mss(&self) -> u16 {
        self.mss
    }

    fn peer_mss(offered: u16, ours: u16) -> u16 {
        offered.clamp(MIN_PEER_MSS, ours.max(MIN_PEER_MSS))
    }

    /// Queues data, as much as there's room for, and says how much that was.
    pub fn send(&mut self, data: &[u8]) -> Result<usize, TcpError> {
        match self.state {
            State::SynSent | State::SynReceived | State::Established | State::CloseWait => {}
            _ => return Err(self.error.unwrap_or(TcpError::NotConnected)),
        }
        if let Some(error) = self.error {
            return Err(error);
        }
        if data.is_empty() {
            return Ok(0);
        }
        match self.tx.push(data) {
            0 => Err(TcpError::WouldBlock),
            count => Ok(count),
        }
    }

    /// Takes data, as much as is there. `Ok(0)` is the end of the stream, for a buffer that isn't
    /// empty. What had arrived before an error can still be read.
    pub fn recv(&mut self, out: &mut [u8]) -> Result<usize, TcpError> {
        let before = self.rx.window();
        let count = self.rx.pop(out);
        if count > 0 {
            // Tell the far end about the room, if there's enough to be worth a segment.
            let after = self.rx.window();
            let advertised = usize::from(self.last_window);
            if before == 0 || after.saturating_sub(advertised) >= usize::from(self.our_mss).min(RX / 2).max(1) {
                self.ack_now = true;
            }
            return Ok(count);
        }
        if let Some(error) = self.error {
            return Err(error);
        }
        if self.end_of_stream || self.rx_finished() {
            return Ok(0);
        }
        Err(TcpError::WouldBlock)
    }

    fn rx_finished(&self) -> bool {
        matches!(
            self.state,
            State::CloseWait | State::Closing | State::LastAck | State::TimeWait
        )
    }

    /// Whether a read wouldn't have to wait.
    pub fn readable(&self) -> bool {
        self.rx.len > 0 || self.error.is_some() || self.end_of_stream || self.rx_finished()
    }

    /// Whether a write wouldn't have to wait.
    pub fn writable(&self) -> bool {
        self.error.is_some() || (matches!(self.state, State::Established | State::CloseWait) && self.tx.len < TX)
    }

    /// Whether it's got as far as being connected, at any time, including if it's since been closed.
    pub fn is_connecting(&self) -> bool {
        matches!(self.state, State::SynSent | State::SynReceived)
    }

    pub fn unread(&self) -> usize {
        self.rx.len
    }

    /// How much is queued or sent and not yet acknowledged.
    pub fn unacknowledged(&self) -> usize {
        self.tx.len
    }

    /// Says this end has nothing more to send: a FIN follows what's queued.
    pub fn shutdown(&mut self) {
        match self.state {
            State::Established | State::SynReceived => self.state = State::FinWait1,
            State::CloseWait => self.state = State::LastAck,
            State::SynSent | State::Listen => self.state = State::Closed,
            _ => {}
        }
    }

    /// Lets go of it, with its owner gone. Whatever's sending carries on, within a limit. Data that
    /// was received and never read means the far end should hear a reset rather than an orderly close,
    /// as it would otherwise think what it sent was dealt with: RFC 2525.
    pub fn close(&mut self, now: u64) {
        self.orphan_until = Some(now + ORPHAN_MS);
        if self.rx.len > 0 && !matches!(self.state, State::Closed | State::Listen) {
            self.abort();
        } else {
            self.shutdown();
        }
    }

    pub fn is_orphan(&self) -> bool {
        self.orphan_until.is_some()
    }

    /// Says there's no way of reaching the far end, while connecting.
    pub fn unreachable(&mut self) {
        self.fail(TcpError::TimedOut);
    }

    /// Ends it at once, telling the far end if there's one there.
    pub fn abort(&mut self) {
        if matches!(
            self.state,
            State::SynReceived
                | State::Established
                | State::FinWait1
                | State::FinWait2
                | State::CloseWait
                | State::Closing
                | State::LastAck
        ) {
            self.rst_pending = true;
        }
        self.state = State::Closed;
        self.clear_timers();
    }

    fn clear_timers(&mut self) {
        self.rto_deadline = None;
        self.ack_deadline = None;
        self.persist_deadline = None;
        self.ack_now = false;
        self.probe_now = false;
        self.fast_retransmit = false;
    }

    fn fail(&mut self, error: TcpError) {
        self.error = Some(error);
        self.state = State::Closed;
        self.rst_pending = false;
        self.clear_timers();
    }

    fn advertised_window(&self) -> u16 {
        self.rx.window().min(0xffff) as u16
    }

    fn acceptable(&self, seq: u32, length: u32) -> bool {
        let window = self.rx.window() as u32;
        let end = self.rcv_nxt.wrapping_add(window);
        let inside = |at: u32| seq_le(self.rcv_nxt, at) && seq_lt(at, end);
        match (length, window) {
            (0, 0) => seq == self.rcv_nxt,
            (0, _) => inside(seq),
            (_, 0) => false,
            _ => inside(seq) || inside(seq.wrapping_add(length - 1)),
        }
    }

    /// Takes in a segment for this connection. Says if a reset should go straight back.
    pub fn on_segment(&mut self, segment: &Tcp<'_>, now: u64) -> Option<Reset> {
        match self.state {
            State::Closed | State::Listen => None,
            State::SynSent => self.on_segment_syn_sent(segment, now),
            _ => self.on_segment_synchronized(segment, now),
        }
    }

    fn on_segment_syn_sent(&mut self, segment: &Tcp<'_>, now: u64) -> Option<Reset> {
        let ack_ok = seq_lt(self.iss, segment.ack) && seq_le(segment.ack, self.snd_max);
        if segment.has(TCP_ACK) && !ack_ok {
            return (!segment.has(TCP_RST)).then_some(Reset {
                seq: segment.ack,
                ack: None,
            });
        }
        if segment.has(TCP_RST) {
            if segment.has(TCP_ACK) {
                self.fail(TcpError::Refused);
            }
            return None;
        }
        if !segment.has(TCP_SYN) {
            return None;
        }
        self.rcv_nxt = segment.seq.wrapping_add(1);
        self.mss = Self::peer_mss(segment.mss.unwrap_or(self.mss), self.our_mss);
        self.snd_wnd = u32::from(segment.window);
        self.snd_wl1 = segment.seq;
        self.snd_wl2 = segment.ack;
        self.ack_now = true;
        if segment.has(TCP_ACK) {
            self.snd_una = segment.ack;
            if seq_lt(self.snd_nxt, self.snd_una) {
                self.snd_nxt = self.snd_una;
            }
            self.established(now);
        } else {
            // Both ends started at once: send our SYN again, now with an ACK.
            self.state = State::SynReceived;
            self.snd_nxt = self.iss;
            self.rto_deadline = Some(now + self.rto);
        }
        None
    }

    fn established(&mut self, now: u64) {
        self.state = State::Established;
        // RFC 3390, more or less. A short first flight is safe, and a small buffer makes it moot.
        self.cwnd = 4 * u32::from(self.mss);
        self.retries = 0;
        if let Some((_, sent)) = self.timing.take() {
            self.sample_rtt(now.saturating_sub(sent));
        }
        if self.snd_una == self.snd_max {
            self.rto_deadline = None;
        }
    }

    fn sample_rtt(&mut self, sample: u64) {
        match self.srtt {
            None => {
                self.srtt = Some(sample);
                self.rttvar = sample / 2;
            }
            Some(srtt) => {
                self.rttvar = (3 * self.rttvar + srtt.abs_diff(sample)) / 4;
                self.srtt = Some((7 * srtt + sample) / 8);
            }
        }
        let srtt = self.srtt.unwrap_or(sample);
        self.rto = (srtt + (4 * self.rttvar).max(10)).clamp(MIN_RTO_MS, MAX_RTO_MS);
    }

    fn on_segment_synchronized(&mut self, segment: &Tcp<'_>, now: u64) -> Option<Reset> {
        let syn = u32::from(segment.has(TCP_SYN));
        let fin = u32::from(segment.has(TCP_FIN));
        let length = segment.payload.len() as u32 + syn + fin;
        if !self.acceptable(segment.seq, length) {
            if self.state == State::SynReceived && segment.has(TCP_SYN) && segment.seq.wrapping_add(1) == self.rcv_nxt {
                // Its SYN again: our answer must have gone missing.
                self.snd_nxt = self.iss;
            } else if !segment.has(TCP_RST) {
                self.ack_now = true;
                if self.state == State::TimeWait && segment.has(TCP_FIN) {
                    // Its FIN again, as our ACK must have gone missing.
                    self.time_wait_until = now + TIME_WAIT_MS;
                }
            }
            return None;
        }
        if segment.has(TCP_RST) {
            // RFC 5961: only the exact next sequence number will do. Anything else in the window might
            // be a blind guess, and gets an ACK that a real reset's sender can use to try again.
            if segment.seq == self.rcv_nxt {
                self.on_reset();
            } else {
                self.ack_now = true;
            }
            return None;
        }
        if segment.has(TCP_SYN) {
            self.ack_now = true;
            return None;
        }
        if !segment.has(TCP_ACK) {
            return None;
        }
        if self.state == State::SynReceived {
            if seq_lt(self.snd_una, segment.ack) && seq_le(segment.ack, self.snd_max) {
                self.snd_una = segment.ack;
                if seq_lt(self.snd_nxt, self.snd_una) {
                    self.snd_nxt = self.snd_una;
                }
                self.snd_wnd = u32::from(segment.window);
                self.snd_wl1 = segment.seq;
                self.snd_wl2 = segment.ack;
                self.established(now);
            } else {
                return Some(Reset {
                    seq: segment.ack,
                    ack: None,
                });
            }
        } else if !self.on_ack(segment, now) {
            return None;
        }
        if self.state == State::Closed {
            return None;
        }
        self.take_data(segment, now);
        None
    }

    fn on_reset(&mut self) {
        match self.state {
            State::SynReceived => self.fail(TcpError::Refused),
            State::Established | State::FinWait1 | State::FinWait2 | State::CloseWait => self.fail(TcpError::Reset),
            _ => {
                // It's over anyway, and nobody's waiting to hear why.
                self.state = State::Closed;
                self.clear_timers();
            }
        }
    }

    /// Deals with what a segment acknowledges. Says whether to carry on with the rest of it.
    fn on_ack(&mut self, segment: &Tcp<'_>, now: u64) -> bool {
        let ack = segment.ack;
        if self.probing && ack == self.snd_max.wrapping_add(1) {
            self.snd_max = ack;
        }
        if seq_lt(self.snd_max, ack) {
            // RFC 9293: acknowledging what was never sent gets an ACK, and is then ignored.
            self.ack_now = true;
            return false;
        }
        // RFC 5961 again: nor can it be from too long ago to be real.
        let oldest = self.snd_una.wrapping_sub(self.max_window());
        if seq_lt(ack, oldest) {
            self.ack_now = true;
            return false;
        }
        let window = u32::from(segment.window);
        let in_flight = self.snd_max.wrapping_sub(self.snd_una);
        if seq_lt(self.snd_una, ack) {
            self.newly_acked(ack, now);
        } else if ack == self.snd_una
            && segment.payload.is_empty()
            && !segment.has(TCP_FIN)
            && window == self.snd_wnd
            && in_flight > 0
            && window != 0
        {
            self.duplicate_ack();
        }
        // RFC 9293's rule for when a segment can change the window: not an old one.
        if seq_lt(self.snd_wl1, segment.seq) || (self.snd_wl1 == segment.seq && seq_le(self.snd_wl2, ack)) {
            self.snd_wnd = window;
            self.snd_wl1 = segment.seq;
            self.snd_wl2 = ack;
        }
        let fin_acked = self.fin_end.is_some_and(|end| seq_le(end, self.snd_una));
        match self.state {
            State::FinWait1 if fin_acked => self.state = State::FinWait2,
            State::Closing if fin_acked => {
                self.enter_time_wait(now);
                return false;
            }
            State::LastAck if fin_acked => {
                self.state = State::Closed;
                self.clear_timers();
                return false;
            }
            _ => {}
        }
        true
    }

    fn max_window(&self) -> u32 {
        // What a far end is given by RFC 5961 to be behind by, which can be no more than 64 KiB here.
        0x1_0000
    }

    fn newly_acked(&mut self, ack: u32, now: u64) {
        let acked = ack.wrapping_sub(self.snd_una);
        self.tx.drop_front(acked as usize);
        self.snd_una = ack;
        if seq_lt(self.snd_nxt, ack) {
            self.snd_nxt = ack;
        }
        self.retries = 0;
        self.persist_backoff = 0;
        self.probing = false;
        self.dup_acks = 0;
        if let Some((seq, sent)) = self.timing
            && seq_lt(seq, ack)
        {
            self.timing = None;
            self.sample_rtt(now.saturating_sub(sent));
        }
        let mss = u32::from(self.mss);
        match self.recover {
            Some(recover) if seq_le(recover, ack) => {
                self.recover = None;
                self.fast_retransmit = false;
                self.cwnd = self.ssthresh;
            }
            Some(_) => {
                // A partial acknowledgment: RFC 6582, the next hole's start is known, so send that.
                self.fast_retransmit = true;
                self.cwnd = self.cwnd.saturating_sub(acked).saturating_add(mss);
            }
            None => {
                self.fast_retransmit = false;
                self.cwnd = if self.cwnd < self.ssthresh {
                    self.cwnd.saturating_add(acked.min(mss))
                } else {
                    self.cwnd.saturating_add((mss * mss / self.cwnd.max(1)).max(1))
                };
            }
        }
        self.cwnd = self.cwnd.min(0x7fff_ffff);
        self.rto_deadline = (self.snd_una != self.snd_max).then_some(now + self.rto);
    }

    fn duplicate_ack(&mut self) {
        self.dup_acks = self.dup_acks.saturating_add(1);
        let mss = u32::from(self.mss);
        if self.recover.is_some() {
            self.cwnd = self.cwnd.saturating_add(mss);
        } else if self.dup_acks == 3 {
            let flight = self.snd_max.wrapping_sub(self.snd_una);
            self.ssthresh = (flight / 2).max(2 * mss);
            self.cwnd = self.ssthresh + 3 * mss;
            self.recover = Some(self.snd_max);
            self.fast_retransmit = true;
            self.timing = None;
        }
    }

    fn enter_time_wait(&mut self, now: u64) {
        self.state = State::TimeWait;
        self.clear_timers();
        self.time_wait_until = now + TIME_WAIT_MS;
    }

    /// Whether what's coming in on this connection is still being read by anyone.
    fn accepts_data(&self) -> bool {
        matches!(self.state, State::Established | State::FinWait1 | State::FinWait2)
    }

    fn take_data(&mut self, segment: &Tcp<'_>, now: u64) {
        let mut data = segment.payload;
        let mut seq = segment.seq;
        // What's already had is cut off the front.
        if seq_lt(seq, self.rcv_nxt) {
            let skip = self.rcv_nxt.wrapping_sub(seq) as usize;
            data = data.get(skip..).unwrap_or(&[]);
            seq = self.rcv_nxt;
        }
        let offset = seq.wrapping_sub(self.rcv_nxt) as usize;
        // And what doesn't fit is cut off the back, along with a FIN that would have been behind it.
        let room = self.rx.window().saturating_sub(offset);
        let mut fin_fits = segment.has(TCP_FIN);
        if data.len() > room {
            data = data.get(..room).unwrap_or(&[]);
            fin_fits = false;
        }
        if self.accepts_data() {
            if self.is_orphan() && !data.is_empty() {
                // Nobody's going to read it.
                self.abort();
                return;
            }
            // Nothing past where the far end has already said it ends.
            if let Some(end) = self.fin_seq {
                let limit = end.wrapping_sub(self.rcv_nxt) as usize;
                let allowed = limit.saturating_sub(offset);
                if data.len() > allowed {
                    data = data.get(..allowed).unwrap_or(&[]);
                }
            }
            if !data.is_empty() {
                let had_gap = self.rx.ahead_count > 0;
                let moved = self.rx.insert(offset, data);
                self.rcv_nxt = self.rcv_nxt.wrapping_add(moved as u32);
                if moved == 0 || had_gap {
                    // Out of order, or filling a gap with more behind it: the far end needs to know now.
                    self.ack_now = true;
                } else {
                    self.unacked_bytes += moved as u32;
                    if self.unacked_bytes >= 2 * u32::from(self.our_mss) || self.rx.window() < usize::from(self.our_mss)
                    {
                        self.ack_now = true;
                    } else if self.ack_deadline.is_none() {
                        self.ack_deadline = Some(now + DELAYED_ACK_MS);
                    }
                }
            } else if !segment.payload.is_empty() {
                self.ack_now = true;
            }
        } else if !segment.payload.is_empty() {
            self.ack_now = true;
        }
        if fin_fits && self.fin_seq.is_none() {
            self.fin_seq = Some(seq.wrapping_add(data.len() as u32));
        }
        if self.fin_seq == Some(self.rcv_nxt) && self.accepts_data() {
            self.rcv_nxt = self.rcv_nxt.wrapping_add(1);
            self.ack_now = true;
            match self.state {
                State::Established => self.state = State::CloseWait,
                State::FinWait1 => {
                    self.state = State::Closing;
                }
                State::FinWait2 => {
                    self.enter_time_wait(now);
                    self.ack_now = true;
                }
                _ => {}
            }
        }
    }

    /// Lets time pass: everything that happens by itself happens here.
    pub fn tick(&mut self, now: u64) {
        if self.orphan_until.is_some_and(|until| now >= until) {
            self.abort();
        }
        match self.state {
            State::Closed | State::Listen => return,
            State::TimeWait => {
                if now >= self.time_wait_until {
                    self.state = State::Closed;
                    self.clear_timers();
                }
                // An ACK owed to a FIN repeated can still go.
                return;
            }
            _ => {}
        }
        if self.ack_deadline.is_some_and(|deadline| now >= deadline) {
            self.ack_now = true;
            self.ack_deadline = None;
        }
        if self.rto_deadline.is_some_and(|deadline| now >= deadline) {
            self.on_retransmit_timeout(now);
            if self.state == State::Closed {
                return;
            }
        }
        // A window of nothing, and so nothing in flight that an ACK could come back for: ask.
        if self.snd_wnd == 0 && self.tx.len > 0 && self.snd_nxt == self.snd_una {
            match self.persist_deadline {
                None => {
                    self.persist_backoff = self.rto;
                    self.persist_deadline = Some(now + self.persist_backoff);
                }
                Some(deadline) if now >= deadline => {
                    self.probe_now = true;
                    self.persist_backoff = (self.persist_backoff * 2).min(MAX_RTO_MS);
                    self.persist_deadline = Some(now + self.persist_backoff);
                }
                _ => {}
            }
        } else {
            self.persist_deadline = None;
            self.probe_now = false;
        }
    }

    fn on_retransmit_timeout(&mut self, now: u64) {
        let limit = match self.state {
            State::SynSent => MAX_SYN_RETRIES,
            State::SynReceived => MAX_SYN_ACK_RETRIES,
            _ => MAX_RETRIES,
        };
        // With the window shut there's nothing that may be sent again, and whether the far end is
        // still there is for probes to find out: it's allowed to keep it shut for as long as it likes.
        if self.snd_wnd == 0 && self.tx.len > 0 {
            self.snd_nxt = self.snd_una;
            self.timing = None;
            self.rto_deadline = None;
            return;
        }
        if self.retries >= limit {
            self.fail(TcpError::TimedOut);
            return;
        }
        self.retries += 1;
        let mss = u32::from(self.mss);
        let flight = self.snd_max.wrapping_sub(self.snd_una);
        self.ssthresh = (flight / 2).max(2 * mss);
        self.cwnd = mss;
        self.recover = None;
        self.fast_retransmit = false;
        self.dup_acks = 0;
        self.snd_nxt = self.snd_una;
        // Karn's algorithm: the time of a segment sent twice says nothing.
        self.timing = None;
        self.rto = (self.rto * 2).min(MAX_RTO_MS);
        self.rto_deadline = Some(now + self.rto);
    }

    /// What should be sent next, if anything is. Looks at no clock: call [`Tcb::tick`] first.
    pub fn next_segment(&self) -> Option<Segment> {
        let window = self.advertised_window();
        if self.rst_pending {
            return Some(Segment {
                seq: self.snd_max,
                ack: self.rcv_nxt,
                flags: TCP_RST | TCP_ACK,
                window,
                mss: None,
                data_offset: 0,
                data_len: 0,
            });
        }
        match self.state {
            State::Closed | State::Listen => return None,
            State::SynSent | State::SynReceived => {
                if self.snd_nxt != self.iss {
                    return None;
                }
                let flags = if self.state == State::SynSent {
                    TCP_SYN
                } else {
                    TCP_SYN | TCP_ACK
                };
                return Some(Segment {
                    seq: self.iss,
                    ack: if flags & TCP_ACK != 0 { self.rcv_nxt } else { 0 },
                    flags,
                    window,
                    mss: Some(self.our_mss),
                    data_offset: 0,
                    data_len: 0,
                });
            }
            _ => {}
        }
        // With the furthest it's been, even after going back to send something again. The far end may
        // have had all of that, and it won't look at an ACK from before where it is. With both ends
        // going back at once, neither would ever hear the other's ACK.
        let plain_ack = Segment {
            seq: self.snd_max,
            ack: self.rcv_nxt,
            flags: TCP_ACK,
            window,
            mss: None,
            data_offset: 0,
            data_len: 0,
        };
        if self.state == State::TimeWait {
            return self.ack_now.then_some(plain_ack);
        }
        let fin_state = matches!(self.state, State::FinWait1 | State::Closing | State::LastAck);
        // First, what's been lost.
        if self.fast_retransmit {
            let length = self.tx.len.min(usize::from(self.mss));
            let last = length == self.tx.len;
            let fin = fin_state && last;
            if length > 0 || fin {
                return Some(Segment {
                    seq: self.snd_una,
                    ack: self.rcv_nxt,
                    flags: TCP_ACK | if fin { TCP_FIN } else { 0 },
                    window,
                    mss: None,
                    data_offset: 0,
                    data_len: length,
                });
            }
        }
        let offset = self.snd_nxt.wrapping_sub(self.snd_una) as usize;
        let unsent = self.tx.len.saturating_sub(offset);
        let in_flight = self.snd_nxt.wrapping_sub(self.snd_una);
        let room = self.snd_wnd.min(self.cwnd).saturating_sub(in_flight) as usize;
        let length = unsent.min(room).min(usize::from(self.mss));
        let is_all_unsent = length == unsent;
        let full = length == usize::from(self.mss);
        // Nagle's rule, and not sending a dribble into a window that's nearly closed.
        let may_send_short = in_flight == 0 || (self.nodelay && is_all_unsent);
        let mut send = length > 0 && (full || may_send_short);
        // A FIN goes with the last of the data, unless it's already gone, and needs no room to do so.
        let fin_gone = offset > self.tx.len;
        let fin = fin_state && !fin_gone && is_all_unsent;
        if fin {
            send = true;
        }
        if send {
            let push = if is_all_unsent && length > 0 { TCP_PSH } else { 0 };
            return Some(Segment {
                seq: self.snd_nxt,
                ack: self.rcv_nxt,
                flags: TCP_ACK | push | if fin { TCP_FIN } else { 0 },
                window,
                mss: None,
                data_offset: offset,
                data_len: length,
            });
        }
        if self.probe_now && self.tx.len > 0 {
            return Some(Segment {
                seq: self.snd_una,
                ack: self.rcv_nxt,
                flags: TCP_ACK,
                window,
                mss: None,
                data_offset: 0,
                data_len: 1,
            });
        }
        self.ack_now.then_some(plain_ack)
    }

    /// Copies a segment's data to where it's going to go.
    pub fn write_data(&self, segment: &Segment, out: &mut [u8]) {
        self.tx.copy_out(segment.data_offset, &mut out[..segment.data_len]);
    }

    /// Says that a segment from [`Tcb::next_segment`] is on its way.
    pub fn segment_sent(&mut self, segment: &Segment, now: u64) {
        if segment.flags & TCP_RST != 0 {
            self.rst_pending = false;
            return;
        }
        self.ack_now = false;
        self.ack_deadline = None;
        self.unacked_bytes = 0;
        self.last_window = segment.window;
        let length = segment.sequence_length();
        if length == 0 {
            return;
        }
        let end = segment.seq.wrapping_add(length);
        let new_data = seq_le(self.snd_max, segment.seq);
        let is_retransmission = self.fast_retransmit && segment.seq == self.snd_una;
        let is_probe = self.probe_now && segment.seq == self.snd_una && segment.flags & TCP_FIN == 0;
        if is_retransmission {
            self.fast_retransmit = false;
        } else if is_probe {
            self.probe_now = false;
            self.probing = true;
            return;
        } else {
            self.snd_nxt = end;
        }
        if seq_lt(self.snd_max, end) {
            self.snd_max = end;
        }
        if segment.flags & TCP_FIN != 0 {
            self.fin_end = Some(end);
        }
        if new_data && self.timing.is_none() {
            self.timing = Some((segment.seq, now));
        }
        if self.rto_deadline.is_none() || is_retransmission {
            self.rto_deadline = Some(now + self.rto);
        }
    }

    /// When [`Tcb::tick`] next has something to do, if it will.
    pub fn next_deadline(&self) -> Option<u64> {
        let mut soonest = self.orphan_until;
        for deadline in [self.rto_deadline, self.ack_deadline, self.persist_deadline] {
            soonest = match (soonest, deadline) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            };
        }
        if self.state == State::TimeWait {
            soonest = Some(soonest.map_or(self.time_wait_until, |at| at.min(self.time_wait_until)));
        }
        soonest
    }

    /// Whether there's something to send without waiting for a timer.
    pub fn wants_to_send(&self) -> bool {
        self.next_segment().is_some()
    }
}

impl<const TX: usize, const RX: usize> Default for Tcb<TX, RX> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests;
