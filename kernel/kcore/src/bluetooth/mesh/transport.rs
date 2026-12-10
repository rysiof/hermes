//! The lower and upper transport layers, Mesh Protocol 3.5 and 3.6: an access message encrypted under an application
//! or device key, and carried whole in one network PDU or in up to [`MAX_SEGMENTS`] segments of 12 bytes, which a
//! unicast destination acknowledges by Segment Acknowledgment, and the sender sends again until it has.

use super::crypto::{Crypto, NONCE_APPLICATION, NONCE_DEVICE, access_nonce};
use crate::bluetooth::Buf;

/// The most segments of a message this end sends or puts back together: 8 of 12 bytes, so access messages of up to
/// 92 bytes with a 4-byte TransMIC. The specification allows 32 (Zephyr's `BT_MESH_RX_SEG_MAX`, `TX_SEG_MAX`).
pub const MAX_SEGMENTS: usize = 8;
/// A segment of an access message's upper transport PDU.
pub const SEGMENT_LEN: usize = 12;
/// The longest upper transport PDU: the segments' room.
pub const MAX_UPPER: usize = MAX_SEGMENTS * SEGMENT_LEN;
/// The longest access payload, its opcode and parameters, with a 4-byte TransMIC.
pub const MAX_ACCESS: usize = MAX_UPPER - 4;
/// The longest upper transport PDU an unsegmented access message carries: 3.5.2.1.
pub const MAX_UNSEGMENTED: usize = 15;

/// The transport control opcode of a Segment Acknowledgment, 3.5.2.3.1.
pub const OP_SEG_ACK: u8 = 0x00;

pub type Upper = Buf<MAX_UPPER>;

/// What a lower transport PDU of CTL 0 or 1 is, taken apart: 3.5.2.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Lower<'a> {
    /// An unsegmented access message: AKF and AID, and the upper transport PDU.
    Access { akf: bool, aid: u8, upper: &'a [u8] },
    /// A segment of an access message: AKF, AID, SZMIC, SeqZero, SegO, SegN and the segment.
    Segment {
        akf: bool,
        aid: u8,
        szmic: bool,
        seq_zero: u16,
        seg_o: u8,
        seg_n: u8,
        data: &'a [u8],
    },
    /// A Segment Acknowledgment: OBO, SeqZero and BlockAck.
    Ack { obo: bool, seq_zero: u16, block: u32 },
    /// Any other control message, or a segment of one, which nothing here takes.
    Control { opcode: u8 },
}

impl<'a> Lower<'a> {
    pub fn parse(ctl: bool, t: &'a [u8]) -> Option<Self> {
        let first = *t.first()?;
        let seg = first & 0x80 != 0;
        if !ctl {
            let akf = first & 0x40 != 0;
            let aid = first & 0x3f;
            if !seg {
                // The TransMIC at least, and an opcode: 3.6.2.
                return (t.len() >= 6).then_some(Self::Access {
                    akf,
                    aid,
                    upper: &t[1..],
                });
            }
            if t.len() < 5 {
                return None;
            }
            let h = u32::from_be_bytes([0, t[1], t[2], t[3]]);
            let seg_o = ((h >> 5) & 0x1f) as u8;
            let seg_n = (h & 0x1f) as u8;
            if seg_o > seg_n {
                return None;
            }
            return Some(Self::Segment {
                akf,
                aid,
                szmic: h & 0x80_0000 != 0,
                seq_zero: ((h >> 10) & 0x1fff) as u16,
                seg_o,
                seg_n,
                data: &t[4..],
            });
        }
        let opcode = first & 0x7f;
        if !seg && opcode == OP_SEG_ACK {
            if t.len() != 7 {
                return None;
            }
            let h = u16::from_be_bytes([t[1], t[2]]);
            return Some(Self::Ack {
                obo: h & 0x8000 != 0,
                seq_zero: (h >> 2) & 0x1fff,
                block: u32::from_be_bytes([t[3], t[4], t[5], t[6]]),
            });
        }
        Some(Self::Control { opcode })
    }
}

/// An unsegmented access message's lower transport PDU.
pub fn unsegmented(akf: bool, aid: u8, upper: &[u8]) -> Option<Buf<16>> {
    let mut b = Buf::new();
    b.push(u8::from(akf) << 6 | (aid & 0x3f));
    b.extend(upper).then_some(b)
}

/// Segment `seg_o` of an access message whose upper transport PDU is `upper`.
pub fn segment(akf: bool, aid: u8, seq_zero: u16, seg_o: u8, upper: &[u8]) -> Buf<16> {
    let seg_n = (upper.len().div_ceil(SEGMENT_LEN) - 1) as u32;
    let h = u32::from(seq_zero & 0x1fff) << 10 | u32::from(seg_o) << 5 | seg_n;
    let mut b = Buf::new();
    b.push(0x80 | u8::from(akf) << 6 | (aid & 0x3f));
    b.extend(&h.to_be_bytes()[1..]);
    let start = usize::from(seg_o) * SEGMENT_LEN;
    b.extend(&upper[start..(start + SEGMENT_LEN).min(upper.len())]);
    b
}

/// A Segment Acknowledgment's lower transport PDU.
pub fn ack(seq_zero: u16, block: u32) -> Buf<16> {
    let mut b = Buf::new();
    b.push(OP_SEG_ACK);
    b.extend(&((seq_zero & 0x1fff) << 2).to_be_bytes());
    b.extend(&block.to_be_bytes());
    b
}

/// The 24-bit SEQ of a segmented message's first segment, its SeqAuth's low bits, from a segment's SEQ and its
/// SeqZero: the latest SEQ at or before `seq` whose low 13 bits are SeqZero, 3.5.3.1.
pub fn seq_auth(seq: u32, seq_zero: u16) -> u32 {
    seq.wrapping_sub(seq.wrapping_sub(u32::from(seq_zero)) & 0x1fff) & 0x00ff_ffff
}

/// Which key an access message is under.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Key {
    /// An application key, by its AID: AKF 1.
    App { key: [u8; 16], aid: u8 },
    /// A device key: AKF 0.
    Device([u8; 16]),
}

impl Key {
    fn parts(&self) -> (&[u8; 16], u8, bool, u8) {
        match self {
            Self::App { key, aid } => (key, NONCE_APPLICATION, true, *aid),
            Self::Device(key) => (key, NONCE_DEVICE, false, 0),
        }
    }

    pub fn akf(&self) -> bool {
        self.parts().2
    }

    pub fn aid(&self) -> u8 {
        self.parts().3
    }
}

/// The upper transport access PDU of `payload`: encrypted under `key`, with a 4-byte TransMIC, 3.6.4.
pub fn seal(c: &Crypto, key: &Key, seq: u32, src: u16, dst: u16, iv_index: u32, payload: &[u8]) -> Option<Upper> {
    if payload.is_empty() || payload.len() > MAX_ACCESS {
        return None;
    }
    let (k, kind, _, _) = key.parts();
    let mut out = [0u8; MAX_UPPER];
    out[..payload.len()].copy_from_slice(payload);
    let nonce = access_nonce(kind, false, seq, src, dst, iv_index);
    let (data, mic) = out[..payload.len() + 4].split_at_mut(payload.len());
    c.ccm_seal(k, &nonce, &[], data, mic);
    Buf::from_slice(&out[..payload.len() + 4])
}

/// The access payload of an upper transport PDU under `key`, if its TransMIC, 8 bytes if `szmic`, checks. `seq` is
/// SeqAuth's low 24 bits.
#[allow(clippy::too_many_arguments)]
pub fn open(
    c: &Crypto,
    key: &Key,
    szmic: bool,
    seq: u32,
    src: u16,
    dst: u16,
    iv_index: u32,
    upper: &[u8],
) -> Option<Buf<MAX_ACCESS>> {
    let mic_len = if szmic { 8 } else { 4 };
    if upper.len() <= mic_len || upper.len() - mic_len > MAX_ACCESS {
        return None;
    }
    let (k, kind, _, _) = key.parts();
    let n = upper.len() - mic_len;
    let mut data = [0u8; MAX_ACCESS];
    data[..n].copy_from_slice(&upper[..n]);
    let nonce = access_nonce(kind, szmic, seq, src, dst, iv_index);
    c.ccm_open(k, &nonce, &[], &mut data[..n], &upper[n..])
        .then(|| Buf::from_slice(&data[..n]))?
}

/// A segmented message being put back together, 3.5.3.3: from whom, its SeqAuth, its segments so far and when the
/// last came, and when to acknowledge them.
#[derive(Clone, Copy, Debug)]
pub struct Reassembly {
    pub src: u16,
    pub dst: u16,
    pub iv_index: u32,
    pub seq_auth: u32,
    pub seg_n: u8,
    pub akf: bool,
    pub aid: u8,
    pub szmic: bool,
    pub ttl: u8,
    pub received: u32,
    /// The newest SEQ of its segments, which the replay list takes once the message is.
    pub last_seq: u32,
    pub data: [u8; MAX_UPPER],
    pub len: usize,
    /// When it's given up on, with nothing more come: the incomplete timer.
    pub expires_ms: u32,
    /// When the segments so far are acknowledged, if they're to be: the acknowledgment timer.
    pub ack_ms: Option<u32>,
}

impl Reassembly {
    pub fn all(seg_n: u8) -> u32 {
        if seg_n >= 31 {
            u32::MAX
        } else {
            (1u32 << (seg_n + 1)) - 1
        }
    }

    pub fn complete(&self) -> bool {
        self.received == Self::all(self.seg_n)
    }
}

/// A segmented message being sent, 3.5.3.2: its upper transport PDU, whom to, and which segments have been
/// acknowledged; how many more times the rest are sent, and when.
#[derive(Clone, Copy, Debug)]
pub struct Sending {
    pub dst: u16,
    pub ttl: u8,
    pub akf: bool,
    pub aid: u8,
    pub seq_zero: u16,
    pub upper: Upper,
    pub acked: u32,
    pub retransmits: u8,
    pub next_ms: u32,
}

impl Sending {
    pub fn seg_n(&self) -> u8 {
        (self.upper.as_slice().len().div_ceil(SEGMENT_LEN) - 1) as u8
    }
}
