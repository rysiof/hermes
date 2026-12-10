//! PB-ADV, Mesh Protocol 5.2.2 and 5.3: the provisioning bearer over advertising. A link, opened by the provisioner
//! by its device's UUID and acknowledged, carries provisioning PDUs as transactions: each split into a Transaction
//! Start of up to 20 bytes and Transaction Continuations of up to 23, with its length and TS 27.010's FCS, sent again
//! every [`RETRANSMIT_MS`] until the other end acknowledges it, and given up on after [`TRANSACTION_TIMEOUT_MS`].

use super::crypto::fcs;
use super::prov::{MAX_PDU, Pdu};
use super::{AD_PB_ADV, AdData};
use crate::bluetooth::{Buf, Queue};

/// How often a transaction or Link Open not yet acknowledged is sent again: Zephyr's
/// `BT_MESH_PB_ADV_RETRANS_TIMEOUT`.
pub const RETRANSMIT_MS: u32 = 500;
/// How long a transaction may go unacknowledged before the link's closed, 5.3.2.
pub const TRANSACTION_TIMEOUT_MS: u32 = 30_000;
/// How long a provisioner tries to open a link, and how long a link may go with nothing heard on it: 5.3.2's link
/// timeout.
pub const LINK_TIMEOUT_MS: u32 = 60_000;

const START_DATA: usize = 20;
const CONTINUATION_DATA: usize = 23;
/// The most segments of a transaction: a Public Key's 65 bytes are 3.
const MAX_SEGMENTS: usize = 1 + (MAX_PDU - START_DATA).div_ceil(CONTINUATION_DATA);

/// Link Close's reasons, 5.3.1.4.3.
pub mod close {
    pub const SUCCESS: u8 = 0x00;
    pub const TIMEOUT: u8 = 0x01;
    pub const FAIL: u8 = 0x02;
}

const LINK_OPEN: u8 = 0x00;
const LINK_ACK: u8 = 0x01;
const LINK_CLOSE: u8 = 0x02;

/// What happened on the link.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum LinkEvent {
    Opened,
    /// A whole provisioning PDU, its FCS right, new on this link.
    Pdu(Pdu),
    /// The link's closed, by the peer or by a timeout, with Link Close's reason.
    Closed(u8),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum State {
    Idle,
    /// A provisioner's Link Open, sent until it's acknowledged.
    Opening,
    Open,
}

/// A transaction coming in.
#[derive(Clone, Copy, Debug)]
struct Incoming {
    num: u8,
    total: usize,
    fcs: u8,
    seg_n: u8,
    got: u8,
    data: [u8; MAX_PDU],
}

/// One end of a PB-ADV link.
#[derive(Clone, Copy, Debug)]
pub struct Link {
    provisioner: bool,
    state: State,
    id: u32,
    uuid: [u8; 16],
    /// The number of the transaction this end's sending, or will send next.
    tx_num: u8,
    tx: Option<Pdu>,
    tx_next_ms: u32,
    tx_deadline_ms: u32,
    rx: Option<Incoming>,
    /// The peer's last whole transaction's number, acknowledged again if it comes again.
    last_rx: Option<u8>,
    heard_ms: u32,
    out: Queue<AdData, 6>,
    events: Queue<LinkEvent, 4>,
}

impl Link {
    pub const IDLE: Self = Self {
        provisioner: false,
        state: State::Idle,
        id: 0,
        uuid: [0; 16],
        tx_num: 0,
        tx: None,
        tx_next_ms: 0,
        tx_deadline_ms: 0,
        rx: None,
        last_rx: None,
        heard_ms: 0,
        out: Queue::new(),
        events: Queue::new(),
    };

    pub fn is_open(&self) -> bool {
        self.state == State::Open
    }

    pub fn is_idle(&self) -> bool {
        self.state == State::Idle
    }

    /// The device's UUID, which the link was opened to.
    pub fn uuid(&self) -> [u8; 16] {
        self.uuid
    }

    /// The next advertisement's data, an AD structure, to send once.
    pub fn take(&mut self) -> Option<AdData> {
        self.out.pop()
    }

    pub fn take_event(&mut self) -> Option<LinkEvent> {
        self.events.pop()
    }

    fn ad(&mut self, num: u8, gp: &[u8]) {
        let mut b = Buf::new();
        b.push((1 + 4 + 1 + gp.len()) as u8);
        b.push(AD_PB_ADV);
        b.extend(&self.id.to_be_bytes());
        b.push(num);
        b.extend(gp);
        // A full queue loses it, as the air would: it's sent again.
        let _ = self.out.push(b);
    }

    fn control(&mut self, opcode: u8, params: &[u8]) {
        let mut gp = [0u8; 17];
        gp[0] = opcode << 2 | 0x03;
        gp[1..1 + params.len()].copy_from_slice(params);
        self.ad(0, &gp[..1 + params.len()]);
    }

    /// A provisioner opens a link to the device with `uuid`, with `id` for it.
    pub fn open(&mut self, id: u32, uuid: [u8; 16], now_ms: u32) {
        *self = Self::IDLE;
        self.provisioner = true;
        self.state = State::Opening;
        self.id = id;
        self.uuid = uuid;
        self.tx_num = 0;
        self.heard_ms = now_ms;
        self.tx_next_ms = now_ms;
        self.tick(now_ms);
    }

    /// Closes the link, saying why, three times as Zephyr does, as nothing acknowledges it.
    pub fn close(&mut self, reason: u8) {
        if self.state == State::Idle {
            return;
        }
        for _ in 0..3 {
            self.control(LINK_CLOSE, &[reason]);
        }
        self.state = State::Idle;
        self.tx = None;
        self.rx = None;
    }

    /// Sends a provisioning PDU as the next transaction. False if one's still going.
    pub fn send(&mut self, pdu: &[u8], now_ms: u32) -> bool {
        if self.state != State::Open || self.tx.is_some() {
            return false;
        }
        self.tx = Buf::from_slice(pdu);
        self.tx_deadline_ms = now_ms.wrapping_add(TRANSACTION_TIMEOUT_MS);
        self.send_segments();
        self.tx_next_ms = now_ms.wrapping_add(RETRANSMIT_MS);
        true
    }

    /// Whether a transaction's waiting for its acknowledgment.
    pub fn busy(&self) -> bool {
        self.tx.is_some()
    }

    fn send_segments(&mut self) {
        let Some(pdu) = self.tx else { return };
        let p = pdu.as_slice();
        let seg_n = if p.len() <= START_DATA {
            0
        } else {
            (p.len() - START_DATA).div_ceil(CONTINUATION_DATA)
        };
        let first = p.len().min(START_DATA);
        let mut gp = [0u8; 4 + START_DATA];
        gp[0] = (seg_n as u8) << 2;
        gp[1..3].copy_from_slice(&(p.len() as u16).to_be_bytes());
        gp[3] = fcs(p);
        gp[4..4 + first].copy_from_slice(&p[..first]);
        let num = self.tx_num;
        self.ad(num, &gp[..4 + first]);
        for i in 1..=seg_n {
            let start = START_DATA + (i - 1) * CONTINUATION_DATA;
            let end = (start + CONTINUATION_DATA).min(p.len());
            let mut gp = [0u8; 1 + CONTINUATION_DATA];
            gp[0] = (i as u8) << 2 | 0x02;
            gp[1..1 + end - start].copy_from_slice(&p[start..end]);
            self.ad(num, &gp[..1 + end - start]);
        }
    }

    /// When [`Link::tick`] has something to do.
    pub fn deadline(&self) -> Option<u32> {
        match self.state {
            State::Opening => Some(self.tx_next_ms),
            State::Open if self.tx.is_some() => Some(self.tx_next_ms),
            State::Open => Some(self.heard_ms.wrapping_add(LINK_TIMEOUT_MS)),
            State::Idle => None,
        }
    }

    /// Sends again what's unacknowledged, and gives up on what's taken too long.
    pub fn tick(&mut self, now_ms: u32) {
        let due = |at: u32| now_ms.wrapping_sub(at) as i32 >= 0;
        match self.state {
            State::Opening => {
                if due(self.heard_ms.wrapping_add(LINK_TIMEOUT_MS)) {
                    self.state = State::Idle;
                    let _ = self.events.push(LinkEvent::Closed(close::TIMEOUT));
                } else if due(self.tx_next_ms) {
                    let uuid = self.uuid;
                    self.control(LINK_OPEN, &uuid);
                    self.tx_next_ms = now_ms.wrapping_add(RETRANSMIT_MS);
                }
            }
            State::Open => {
                if self.tx.is_some() && due(self.tx_deadline_ms) || due(self.heard_ms.wrapping_add(LINK_TIMEOUT_MS)) {
                    self.close(close::TIMEOUT);
                    let _ = self.events.push(LinkEvent::Closed(close::TIMEOUT));
                } else if self.tx.is_some() && due(self.tx_next_ms) {
                    self.send_segments();
                    self.tx_next_ms = now_ms.wrapping_add(RETRANSMIT_MS);
                }
            }
            State::Idle => {}
        }
    }

    /// A PB-ADV PDU, the AD structure's data after its type. A device that isn't provisioned takes a Link Open to
    /// `own_uuid`, if it's given one.
    pub fn received(&mut self, p: &[u8], own_uuid: Option<&[u8; 16]>, now_ms: u32) {
        if p.len() < 6 {
            return;
        }
        let id = u32::from_be_bytes([p[0], p[1], p[2], p[3]]);
        let num = p[4];
        let gp = &p[5..];
        let gpcf = gp[0] & 0x03;
        if gpcf == 0x03 {
            return self.bearer_control(id, gp[0] >> 2, &gp[1..], own_uuid, now_ms);
        }
        if self.state != State::Open || id != self.id {
            return;
        }
        self.heard_ms = now_ms;
        match gpcf {
            0x01 => {
                if self.tx.is_some() && num == self.tx_num {
                    self.tx = None;
                    self.tx_num = self.next_num(self.tx_num);
                }
            }
            0x00 => self.transaction_start(num, gp),
            _ => self.transaction_continuation(num, gp),
        }
    }

    /// The transaction number after `n`, in this end's half: a provisioner's 0x00 to 0x7f, a device's 0x80 to 0xff.
    fn next_num(&self, n: u8) -> u8 {
        let base = if self.provisioner { 0x00 } else { 0x80 };
        base | (n.wrapping_add(1) & 0x7f)
    }

    fn bearer_control(&mut self, id: u32, opcode: u8, params: &[u8], own_uuid: Option<&[u8; 16]>, now_ms: u32) {
        match opcode {
            LINK_OPEN if params.len() == 16 && !self.provisioner => {
                let Some(uuid) = own_uuid else { return };
                if params != uuid {
                    return;
                }
                if self.state == State::Idle {
                    *self = Self::IDLE;
                    self.state = State::Open;
                    self.id = id;
                    self.uuid = *uuid;
                    self.tx_num = 0x80;
                    self.heard_ms = now_ms;
                    let _ = self.events.push(LinkEvent::Opened);
                } else if id != self.id {
                    // One link at a time.
                    return;
                }
                // Each Link Open is acknowledged, as the first acknowledgment may be lost.
                self.control(LINK_ACK, &[]);
            }
            LINK_ACK if params.is_empty() && self.state == State::Opening && id == self.id => {
                self.state = State::Open;
                self.heard_ms = now_ms;
                let _ = self.events.push(LinkEvent::Opened);
            }
            LINK_CLOSE if params.len() == 1 && self.state != State::Idle && id == self.id => {
                self.state = State::Idle;
                self.tx = None;
                self.rx = None;
                let _ = self.events.push(LinkEvent::Closed(params[0]));
            }
            _ => {}
        }
    }

    fn ack(&mut self, num: u8) {
        self.ad(num, &[0x01]);
    }

    fn transaction_start(&mut self, num: u8, gp: &[u8]) {
        if gp.len() < 5 {
            return;
        }
        if self.last_rx == Some(num) {
            // Done already: the acknowledgment was lost.
            return self.ack(num);
        }
        let seg_n = gp[0] >> 2;
        let total = usize::from(u16::from_be_bytes([gp[1], gp[2]]));
        let data = &gp[4..];
        let first_len = total.min(START_DATA);
        // The length's within a PDU, the segments are as many as it takes, and the first is as long as it should be.
        let expect_n = if total <= START_DATA {
            0
        } else {
            (total - START_DATA).div_ceil(CONTINUATION_DATA)
        };
        if total == 0 || total > MAX_PDU || usize::from(seg_n) != expect_n || data.len() != first_len {
            return;
        }
        if self.rx.is_some_and(|r| r.num == num) && self.rx.is_some_and(|r| r.got & 1 != 0) {
            return;
        }
        let mut rx = match self.rx {
            // Continuations that came first are kept, those that fit; the FCS checks what they hold.
            Some(r) if r.num == num => Incoming {
                total,
                seg_n,
                got: r.got & ((1u8 << (seg_n + 1)) - 1),
                ..r
            },
            _ => Incoming {
                num,
                total,
                fcs: gp[3],
                seg_n,
                got: 0,
                data: [0; MAX_PDU],
            },
        };
        rx.fcs = gp[3];
        rx.data[..first_len].copy_from_slice(data);
        rx.got |= 1;
        self.rx = Some(rx);
        self.finish();
    }

    fn transaction_continuation(&mut self, num: u8, gp: &[u8]) {
        let index = usize::from(gp[0] >> 2);
        if self.last_rx == Some(num) {
            return self.ack(num);
        }
        // A continuation may come before its start: it's kept, its length checked once the start says the total.
        let mut rx = match self.rx {
            Some(r) if r.num == num => r,
            _ => Incoming {
                num,
                total: 0,
                fcs: 0,
                seg_n: (MAX_SEGMENTS - 1) as u8,
                got: 0,
                data: [0; MAX_PDU],
            },
        };
        if index == 0 || index > usize::from(rx.seg_n) {
            return;
        }
        let start = START_DATA + (index - 1) * CONTINUATION_DATA;
        let data = &gp[1..];
        if data.is_empty() || start + data.len() > MAX_PDU {
            return;
        }
        if rx.got & 1 != 0 {
            let want = (rx.total - start).min(CONTINUATION_DATA);
            if data.len() != want {
                return;
            }
        }
        rx.data[start..start + data.len()].copy_from_slice(data);
        rx.got |= 1 << index;
        self.rx = Some(rx);
        self.finish();
    }

    /// Hands over a transaction that's whole, if its FCS is right, and acknowledges it.
    fn finish(&mut self) {
        let Some(rx) = self.rx else { return };
        let all = (1u16 << (rx.seg_n + 1)) - 1;
        if rx.got & 1 == 0 || u16::from(rx.got) != all {
            return;
        }
        self.rx = None;
        let pdu = &rx.data[..rx.total];
        if fcs(pdu) != rx.fcs {
            // Not acknowledged: it comes again.
            return;
        }
        self.ack(rx.num);
        self.last_rx = Some(rx.num);
        if let Some(p) = Buf::from_slice(pdu) {
            let _ = self.events.push(LinkEvent::Pdu(p));
        }
    }
}
