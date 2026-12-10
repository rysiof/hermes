//! The network layer, Mesh Protocol 3.4: a network PDU's format, its encryption and obfuscation under a network
//! key, the message cache that drops what's been seen, and the replay protection list that drops what's old.

use super::crypto::{Crypto, NetKeys, network_nonce};
use crate::bluetooth::Buf;

/// The longest network PDU, what one advertisement's mesh message AD carries: 3.4.4.
pub const MAX_PDU: usize = 29;
/// The longest lower transport PDU, with a 4-byte NetMIC (CTL 0) or an 8-byte one (CTL 1).
pub const MAX_TRANSPORT: usize = 16;
pub const MAX_CONTROL_TRANSPORT: usize = 12;
/// SEQ is 24 bits.
pub const SEQ_MAX: u32 = 0x00ff_ffff;

/// A network PDU, decrypted: 3.4.4's fields.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct NetPdu {
    pub ctl: bool,
    pub ttl: u8,
    pub seq: u32,
    pub src: u16,
    pub dst: u16,
    pub transport: Buf<MAX_TRANSPORT>,
}

impl NetPdu {
    fn mic_len(ctl: bool) -> usize {
        if ctl { 8 } else { 4 }
    }
}

/// Encrypts and obfuscates `pdu` under `keys` at `iv_index`: IVI and NID, the obfuscated CTL, TTL, SEQ and SRC, then
/// DST and the transport PDU encrypted, and the NetMIC. None if the transport PDU is empty, or too long for CTL.
pub fn encode(c: &Crypto, keys: &NetKeys, iv_index: u32, pdu: &NetPdu) -> Option<Buf<MAX_PDU>> {
    let t = pdu.transport.as_slice();
    let max = if pdu.ctl { MAX_CONTROL_TRANSPORT } else { MAX_TRANSPORT };
    if t.is_empty() || t.len() > max || pdu.ttl > 0x7f || pdu.seq > SEQ_MAX {
        return None;
    }
    let ctl_ttl = u8::from(pdu.ctl) << 7 | pdu.ttl;
    let mut out = [0u8; MAX_PDU];
    out[0] = ((iv_index & 1) as u8) << 7 | keys.nid;
    out[1] = ctl_ttl;
    out[2..5].copy_from_slice(&pdu.seq.to_be_bytes()[1..]);
    out[5..7].copy_from_slice(&pdu.src.to_be_bytes());
    out[7..9].copy_from_slice(&pdu.dst.to_be_bytes());
    out[9..9 + t.len()].copy_from_slice(t);
    let end = 9 + t.len();
    let mic_len = NetPdu::mic_len(pdu.ctl);
    let nonce = network_nonce(ctl_ttl, pdu.seq, pdu.src, iv_index);
    let (data, mic) = out[7..end + mic_len].split_at_mut(end - 7);
    c.ccm_seal(&keys.encryption, &nonce, &[], data, mic);
    let pecb = c.pecb(&keys.privacy, iv_index, &out[7..14]);
    for (o, p) in out[1..7].iter_mut().zip(pecb) {
        *o ^= p;
    }
    Buf::from_slice(&out[..end + mic_len])
}

/// The IV index a PDU with this IVI bit was sent at, for a node at `current`: the current one, or the one before,
/// 3.10.5. At IV index 0 there's none before, so IVI 1 is nothing this node can take.
pub fn iv_index_for(current: u32, ivi: bool) -> Option<u32> {
    if (current & 1 == 1) == ivi {
        Some(current)
    } else {
        current.checked_sub(1)
    }
}

/// A network PDU taken off and decrypted, if it's under `keys`, at `iv_index` or the one before as its IVI says, and
/// its NetMIC checks; with the IV index it was at. Its source has to be a unicast address and its destination
/// assigned, 3.4.2.
pub fn decode(c: &Crypto, keys: &NetKeys, iv_index: u32, raw: &[u8]) -> Option<(NetPdu, u32)> {
    if raw.len() < 14 || raw.len() > MAX_PDU || raw[0] & 0x7f != keys.nid {
        return None;
    }
    let iv = iv_index_for(iv_index, raw[0] & 0x80 != 0)?;
    let pecb = c.pecb(&keys.privacy, iv, &raw[7..14]);
    let mut header = [0u8; 6];
    for (i, h) in header.iter_mut().enumerate() {
        *h = raw[1 + i] ^ pecb[i];
    }
    let ctl = header[0] & 0x80 != 0;
    let mic_len = NetPdu::mic_len(ctl);
    // DST, at least a byte of transport PDU, and the MIC.
    if raw.len() < 7 + 2 + 1 + mic_len {
        return None;
    }
    let seq = u32::from_be_bytes([0, header[1], header[2], header[3]]);
    let src = u16::from_be_bytes([header[4], header[5]]);
    let mut data = [0u8; 2 + MAX_TRANSPORT];
    let n = raw.len() - 7 - mic_len;
    data[..n].copy_from_slice(&raw[7..7 + n]);
    let nonce = network_nonce(header[0], seq, src, iv);
    if !c.ccm_open(&keys.encryption, &nonce, &[], &mut data[..n], &raw[7 + n..]) {
        return None;
    }
    let dst = u16::from_be_bytes([data[0], data[1]]);
    if !super::is_unicast(src) || dst == super::UNASSIGNED {
        return None;
    }
    Some((
        NetPdu {
            ctl,
            ttl: header[0] & 0x7f,
            seq,
            src,
            dst,
            transport: Buf::from_slice(&data[2..n])?,
        },
        iv,
    ))
}

/// The network message cache, 3.4.6.5: the source and SEQ of the last `N` network PDUs taken, so that one heard
/// again, from another relay or another transmission, is dropped rather than handled or relayed again.
#[derive(Clone, Copy, Debug)]
pub struct Cache<const N: usize> {
    entries: [(u16, u32); N],
    next: usize,
}

impl<const N: usize> Cache<N> {
    pub const fn new() -> Self {
        Self {
            entries: [(0, 0); N],
            next: 0,
        }
    }

    /// Whether it's been seen; if it hasn't, it's remembered, in place of the oldest.
    pub fn check_and_add(&mut self, src: u16, seq: u32) -> bool {
        // Source 0 is never a network PDU's, so an empty entry matches nothing.
        if self.entries.contains(&(src, seq)) {
            return true;
        }
        self.entries[self.next] = (src, seq);
        self.next = (self.next + 1) % N;
        false
    }
}

impl<const N: usize> Default for Cache<N> {
    fn default() -> Self {
        Self::new()
    }
}

/// The replay protection list, 3.9.8, Zephyr's `BT_MESH_CRPL`: for each source, the IV index and SEQ of the newest
/// message taken from it, and the SeqAuth of the newest segmented one. A message no newer is dropped. It's
/// [`Rpl::check`]ed as a message comes and [`Rpl::update`]d only once the message has been taken, its TransMIC
/// checked, as Zephyr's is: so what isn't authentic can't move a source on, nor fill the list. A source that
/// doesn't fit in a full list isn't taken.
#[derive(Clone, Copy, Debug)]
pub struct Rpl<const N: usize> {
    entries: [Option<RplEntry>; N],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RplEntry {
    src: u16,
    iv_index: u32,
    seq: u32,
    /// The SeqAuth of the newest segmented message taken at this IV index, if there's been one.
    seg: Option<u32>,
}

impl<const N: usize> Rpl<N> {
    pub const fn new() -> Self {
        Self { entries: [None; N] }
    }

    fn find(&self, src: u16) -> Option<&RplEntry> {
        self.entries.iter().flatten().find(|e| e.src == src)
    }

    /// Whether `seq` at `iv_index` from `src` is newer than the last message taken from it, and there's room for
    /// the source if it's new.
    pub fn check(&self, src: u16, iv_index: u32, seq: u32) -> bool {
        match self.find(src) {
            Some(e) => iv_index > e.iv_index || (iv_index == e.iv_index && seq > e.seq),
            None => self.entries.iter().any(|e| e.is_none()),
        }
    }

    /// The SeqAuth of the newest segmented message taken from `src` at `iv_index`.
    pub fn last_seg(&self, src: u16, iv_index: u32) -> Option<u32> {
        self.find(src).filter(|e| e.iv_index == iv_index).and_then(|e| e.seg)
    }

    /// A message that's been taken: its SEQ, and its SeqAuth if it was segmented.
    pub fn update(&mut self, src: u16, iv_index: u32, seq: u32, seq_auth: Option<u32>) {
        let slot = match self.entries.iter().position(|e| e.is_some_and(|e| e.src == src)) {
            Some(i) => i,
            None => match self.entries.iter().position(|e| e.is_none()) {
                Some(i) => i,
                None => return,
            },
        };
        let old = self.entries[slot].filter(|e| e.iv_index == iv_index);
        let seq = old.map_or(seq, |e| e.seq.max(seq));
        let seg = match (old.and_then(|e| e.seg), seq_auth) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        };
        self.entries[slot] = Some(RplEntry {
            src,
            iv_index,
            seq,
            seg,
        });
    }

    pub fn clear(&mut self) {
        self.entries = [None; N];
    }
}

impl<const N: usize> Default for Rpl<N> {
    fn default() -> Self {
        Self::new()
    }
}
