//! L2CAP's LE credit-based flow control mode, Vol 3 Part A 3.4 and 10.1: a connection-oriented channel, Zephyr's
//! `BT_L2CAP_DYNAMIC_CHANNEL`. An SDU goes as K-frames, the first with the SDU's length in front, each no longer
//! than the receiver's MPS, and each spending one of the credits the receiver gave. The signalling that opens,
//! credits and closes a channel is the host's; this is one channel's data both ways.
//!
//! This end takes one SDU at a time and gives credits one at a time, as Zephyr does: one when the channel opens,
//! another each time a K-frame leaves room for more, which is while an SDU's coming, and once the application has
//! taken a whole one. So a peer never has more on its way than the SDU being put back together can hold.

use super::Buf;

/// The longest SDU this end takes or sends: its MTU.
pub const MTU: usize = 256;
/// The longest K-frame payload this end takes: its MPS. Short, so that an SDU of any size is segmented.
pub const MPS: u16 = 64;
/// The longest K-frame payload this end sends, whatever the peer's MPS: what fits a frame of `l2cap::MAX_FRAME`.
pub const MAX_KFRAME: usize = 247;
/// The least MTU and MPS either end may say, and the most MPS and credits: Vol 3 Part A 4.22, 4.24.
pub const MIN_MTU: u16 = 23;
pub const MIN_MPS: u16 = 23;
pub const MAX_MPS: u16 = 65533;
/// LE's dynamic channel identifiers, Vol 3 Part A 2.1.
pub const FIRST_DYNAMIC_CID: u16 = 0x0040;
pub const LAST_DYNAMIC_CID: u16 = 0x007f;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State {
    /// This end asked for it, with the signal's identifier, and the peer hasn't answered.
    Connecting(u8),
    Open,
    /// This end asked to close it, with the signal's identifier.
    Disconnecting(u8),
}

/// What a K-frame came to.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Received {
    /// Part of an SDU, or one that's whole now.
    Part,
    Sdu,
    /// Something the peer mustn't do, which closes the channel, 3.4.3: a K-frame with no credit for it, longer
    /// than the MPS, an SDU longer than the MTU, or more than the SDU's length said.
    Violation,
}

#[derive(Clone, Copy, Debug)]
pub struct Channel {
    /// The connection's handle.
    pub conn: u16,
    pub psm: u16,
    /// This end's channel identifier, and the peer's.
    pub local: u16,
    pub remote: u16,
    pub state: State,
    pub peer_mtu: u16,
    pub peer_mps: u16,
    /// K-frames the peer has let this end send.
    pub tx_credits: u16,
    /// K-frames this end has let the peer send, and it hasn't.
    pub rx_credits: u16,
    rx: Buf<MTU>,
    /// The SDU's length, once its first K-frame's come.
    rx_expected: Option<usize>,
    /// A whole SDU, for the application to take.
    rx_ready: bool,
    tx: Buf<MTU>,
    /// How much of `tx` has gone, if there's an SDU going.
    tx_sent: Option<usize>,
    /// While a request's waiting for its answer, when it's given up on, in the host's milliseconds.
    pub deadline: u32,
}

impl Channel {
    /// A channel this end's opening, or has accepted.
    pub const fn new(conn: u16, psm: u16, local: u16, state: State) -> Self {
        Self {
            conn,
            psm,
            local,
            remote: 0,
            state,
            peer_mtu: 0,
            peer_mps: 0,
            tx_credits: 0,
            rx_credits: 0,
            rx: Buf::new(),
            rx_expected: None,
            rx_ready: false,
            tx: Buf::new(),
            tx_sent: None,
            deadline: 0,
        }
    }

    /// The peer's side of it, from its request or response: false if what it said isn't allowed.
    pub fn opened(&mut self, remote: u16, mtu: u16, mps: u16, credits: u16) -> bool {
        if !(FIRST_DYNAMIC_CID..=LAST_DYNAMIC_CID).contains(&remote)
            || mtu < MIN_MTU
            || !(MIN_MPS..=MAX_MPS).contains(&mps)
        {
            return false;
        }
        self.remote = remote;
        self.peer_mtu = mtu;
        self.peer_mps = mps;
        self.tx_credits = credits;
        self.state = State::Open;
        true
    }

    /// One K-frame's payload from the peer.
    pub fn receive(&mut self, kframe: &[u8]) -> Received {
        if self.rx_credits == 0 {
            return Received::Violation;
        }
        self.rx_credits -= 1;
        if kframe.len() > usize::from(MPS) || self.rx_ready {
            return Received::Violation;
        }
        let data = match self.rx_expected {
            None => {
                let Some((&[l0, l1], rest)) = kframe.split_first_chunk::<2>() else {
                    return Received::Violation;
                };
                let len = usize::from(u16::from_le_bytes([l0, l1]));
                if len > MTU {
                    return Received::Violation;
                }
                self.rx.clear();
                self.rx_expected = Some(len);
                rest
            }
            Some(_) => kframe,
        };
        let expected = self.rx_expected.unwrap_or(0);
        if self.rx.len + data.len() > expected || !self.rx.extend(data) {
            return Received::Violation;
        }
        if self.rx.len < expected {
            return Received::Part;
        }
        self.rx_expected = None;
        self.rx_ready = true;
        Received::Sdu
    }

    /// Credits to give the peer now: one, if it has none and there's room for what it would send.
    pub fn credits_due(&mut self) -> u16 {
        if self.state != State::Open || self.rx_credits > 0 || self.rx_ready {
            return 0;
        }
        self.rx_credits = 1;
        1
    }

    /// Whether a whole SDU's waiting.
    pub fn has_sdu(&self) -> bool {
        self.rx_ready
    }

    /// How long the SDU that's come is.
    pub fn rx_len(&self) -> u16 {
        self.rx.len as u16
    }

    /// The SDU that came, into `out`, returning how long it was: what didn't fit is lost.
    pub fn take(&mut self, out: &mut [u8]) -> Option<usize> {
        if !self.rx_ready {
            return None;
        }
        let n = self.rx.len.min(out.len());
        out[..n].copy_from_slice(&self.rx.as_slice()[..n]);
        self.rx_ready = false;
        let len = self.rx.len;
        self.rx.clear();
        Some(len)
    }

    /// Whether an SDU's still going.
    pub fn is_sending(&self) -> bool {
        self.tx_sent.is_some()
    }

    /// An SDU to send: false if one's still going, the channel isn't open, or it's longer than the peer's MTU.
    pub fn queue(&mut self, sdu: &[u8]) -> bool {
        if self.state != State::Open || self.is_sending() || sdu.len() > usize::from(self.peer_mtu) {
            return false;
        }
        match Buf::from_slice(sdu) {
            Some(b) => {
                self.tx = b;
                self.tx_sent = Some(0);
                true
            }
            None => false,
        }
    }

    /// How long the next K-frame's payload would be, if there's one to go and a credit for it.
    pub fn next_len(&self) -> Option<usize> {
        let sent = self.tx_sent?;
        if self.state != State::Open || self.tx_credits == 0 {
            return None;
        }
        let mps = usize::from(self.peer_mps).min(MAX_KFRAME);
        let header = if sent == 0 { 2 } else { 0 };
        Some(header + (self.tx.len - sent).min(mps - header))
    }

    /// The next K-frame's payload, spending a credit, and whether it ends the SDU.
    pub fn next_kframe(&mut self) -> Option<(Buf<MAX_KFRAME>, bool)> {
        let len = self.next_len()?;
        let sent = self.tx_sent?;
        let mut k = Buf::new();
        let data = if sent == 0 {
            k.push_u16(self.tx.len as u16);
            len - 2
        } else {
            len
        };
        k.extend(&self.tx.as_slice()[sent..sent + data]);
        self.tx_credits -= 1;
        let sent = sent + data;
        let last = sent == self.tx.len;
        self.tx_sent = if last { None } else { Some(sent) };
        Some((k, last))
    }

    /// The peer's LE Flow Control Credit: false if it would take the credits past 65535, which closes the channel.
    pub fn credit(&mut self, credits: u16) -> bool {
        match self.tx_credits.checked_add(credits) {
            Some(c) => {
                self.tx_credits = c;
                true
            }
            None => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open() -> Channel {
        let mut c = Channel::new(1, 0x29, 0x40, State::Connecting(1));
        assert!(c.opened(0x41, 100, 30, 3));
        c.rx_credits = 1;
        c
    }

    #[test]
    fn what_the_peer_says_has_to_be_allowed() {
        let mut c = Channel::new(1, 0x29, 0x40, State::Connecting(1));
        assert!(!c.opened(0x0004, 100, 30, 1), "a fixed channel's CID");
        assert!(!c.opened(0x41, 22, 30, 1), "an MTU under 23");
        assert!(!c.opened(0x41, 100, 22, 1), "an MPS under 23");
        assert!(!c.opened(0x41, 100, 65534, 1), "an MPS over 65533");
        assert_eq!(c.state, State::Connecting(1));
        assert!(c.opened(0x7f, 23, 23, 0));
        assert_eq!(c.state, State::Open);
    }

    #[test]
    fn an_sdu_longer_than_the_mps_goes_in_kframes_each_on_a_credit() {
        let mut c = open();
        let sdu: std::vec::Vec<u8> = (0..70u8).collect();
        assert!(c.queue(&sdu));
        assert!(!c.queue(&sdu), "one at a time");
        let mut frames = std::vec::Vec::new();
        while let Some((k, last)) = c.next_kframe() {
            assert!(k.len <= 30);
            frames.push((k, last));
        }
        // 2 + 28, then 30, then 12: the third credit's the last.
        assert_eq!(frames.len(), 3);
        assert_eq!(c.tx_credits, 0);
        assert_eq!(&frames[0].0.as_slice()[..2], &[70, 0]);
        assert!(!frames[1].1 && frames[2].1);
        let mut back = std::vec::Vec::new();
        for (k, _) in &frames {
            back.extend_from_slice(k.as_slice());
        }
        assert_eq!(&back[2..], &sdu[..]);
        assert!(!c.is_sending());
    }

    #[test]
    fn sending_waits_for_credits() {
        let mut c = open();
        c.tx_credits = 1;
        let sdu = [7u8; 40];
        assert!(c.queue(&sdu));
        assert!(c.next_kframe().is_some());
        assert_eq!(c.next_kframe().map(|f| f.1), None, "no credit left");
        assert!(c.is_sending());
        assert!(c.credit(1));
        assert_eq!(c.next_kframe().map(|f| f.1), Some(true));
        assert!(c.credit(u16::MAX));
        assert!(!c.credit(1), "past 65535");
    }

    #[test]
    fn an_sdu_longer_than_the_peers_mtu_isnt_sent() {
        let mut c = open();
        assert!(!c.queue(&[0; 101]));
        assert!(c.queue(&[0; 100]));
    }

    #[test]
    fn kframes_come_back_together_one_credit_at_a_time() {
        let mut c = open();
        let mut first = std::vec![200u8, 0];
        first.extend_from_slice(&[1; 62]);
        assert_eq!(c.receive(&first), Received::Part);
        assert_eq!(c.credits_due(), 1);
        assert_eq!(c.receive(&[2; 64]), Received::Part);
        assert_eq!(c.credits_due(), 1);
        assert_eq!(c.receive(&[3; 64]), Received::Part);
        assert_eq!(c.credits_due(), 1);
        assert_eq!(c.receive(&[4; 10]), Received::Sdu);
        assert_eq!(c.credits_due(), 0, "not until it's taken");
        let mut out = [0u8; 256];
        assert_eq!(c.take(&mut out), Some(200));
        assert_eq!((out[0], out[62], out[126], out[199]), (1, 2, 3, 4));
        assert_eq!(c.credits_due(), 1);
    }

    #[test]
    fn a_kframe_with_no_credit_is_a_violation() {
        let mut c = open();
        assert_eq!(c.receive(&[2, 0, 1, 2]), Received::Sdu);
        assert_eq!(c.receive(&[2, 0, 1, 2]), Received::Violation);
        // Mid-SDU too, before this end's given the next credit.
        let mut c = open();
        assert_eq!(c.receive(&[100, 0, 1, 2]), Received::Part);
        assert_eq!(c.receive(&[3, 4]), Received::Violation);
    }

    #[test]
    fn too_long_is_a_violation() {
        let mut c = open();
        let mut first = std::vec![200u8, 0];
        first.extend_from_slice(&[1; 63]);
        assert_eq!(c.receive(&first), Received::Violation, "longer than the MPS");
        let mut c = open();
        assert_eq!(
            c.receive(&[1, 1, 0]),
            Received::Violation,
            "an SDU of 257, over the MTU"
        );
        let mut c = open();
        assert_eq!(
            c.receive(&[3, 0, 1, 2, 3, 4]),
            Received::Violation,
            "more than the SDU's length"
        );
        let mut c = open();
        assert_eq!(c.receive(&[1]), Received::Violation, "no room for the length");
    }

    #[test]
    fn an_empty_sdu_is_whole_at_once() {
        let mut c = open();
        assert_eq!(c.receive(&[0, 0]), Received::Sdu);
        assert_eq!(c.take(&mut [0; 4]), Some(0));
        assert!(c.queue(&[]));
        assert_eq!(c.next_kframe().map(|(k, last)| (k.len, last)), Some((2, true)));
    }
}
