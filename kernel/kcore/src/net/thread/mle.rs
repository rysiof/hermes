//! MLE's messages: a security suite byte, 802.15.4's auxiliary security header with key ID mode 2, the
//! command and its TLVs encrypted by AES-CCM under the MLE key, and a 4-byte MIC. The nonce is the
//! sender's extended address, the frame counter and the security level; the additional data is the IPv6
//! source and destination and the auxiliary header. Thread 1.1's §4.4 and §4.5, as OpenThread does them.

use super::Crypto;
use core::net::Ipv6Addr;

pub const PORT: u16 = 19788;
pub const SUITE_SECURED: u8 = 0;
/// Security level 5, ENC-MIC-32, with key ID mode 2: a 4-byte key source and a key index.
pub const SECURITY_CONTROL: u8 = 0x15;
pub const SECURITY_LEVEL: u8 = 5;
pub const MIC_LEN: usize = 4;
/// Security suite, security control, frame counter, key source and key index.
pub const SECURE_HEADER: usize = 1 + 1 + 4 + 4 + 1;
pub const AUX_HEADER: usize = SECURE_HEADER - 1;

pub mod command {
    pub const ADVERTISEMENT: u8 = 4;
    pub const PARENT_REQUEST: u8 = 9;
    pub const PARENT_RESPONSE: u8 = 10;
    pub const CHILD_ID_REQUEST: u8 = 11;
    pub const CHILD_ID_RESPONSE: u8 = 12;
}

pub mod tlv {
    pub const SOURCE_ADDRESS: u8 = 0;
    pub const MODE: u8 = 1;
    pub const TIMEOUT: u8 = 2;
    pub const CHALLENGE: u8 = 3;
    pub const RESPONSE: u8 = 4;
    pub const LINK_FRAME_COUNTER: u8 = 5;
    pub const MLE_FRAME_COUNTER: u8 = 8;
    pub const ADDRESS16: u8 = 10;
    pub const LEADER_DATA: u8 = 11;
    pub const NETWORK_DATA: u8 = 12;
    pub const TLV_REQUEST: u8 = 13;
    pub const SCAN_MASK: u8 = 14;
    pub const CONNECTIVITY: u8 = 15;
    pub const LINK_MARGIN: u8 = 16;
    pub const VERSION: u8 = 18;
}

/// Why a message wasn't read.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MleError {
    /// Too short, or a TLV running past the end.
    Malformed,
    /// Not secured as MLE has to be: another suite, level or key ID mode.
    Insecure,
    /// A key sequence other than this node's.
    WrongKey,
    /// The MIC isn't right.
    Unauthentic,
    /// A frame counter no greater than one already seen from that sender.
    Replayed,
    /// Not enough room to write it.
    NoRoom,
}

/// Writes TLVs one after another.
pub struct Tlvs<'a> {
    out: &'a mut [u8],
    at: usize,
}

impl<'a> Tlvs<'a> {
    pub fn new(out: &'a mut [u8], command: u8) -> Result<Self, MleError> {
        *out.first_mut().ok_or(MleError::NoRoom)? = command;
        Ok(Tlvs { out, at: 1 })
    }

    pub fn put(&mut self, kind: u8, value: &[u8]) -> Result<&mut Self, MleError> {
        let end = self.at + 2 + value.len();
        let room = self.out.get_mut(self.at..end).ok_or(MleError::NoRoom)?;
        room[0] = kind;
        room[1] = value.len() as u8;
        room[2..].copy_from_slice(value);
        self.at = end;
        Ok(self)
    }

    pub fn len(&self) -> usize {
        self.at
    }

    pub fn is_empty(&self) -> bool {
        self.at <= 1
    }
}

/// A command and its TLVs, decrypted.
#[derive(Clone, Copy, Debug)]
pub struct Message<'a> {
    pub command: u8,
    tlvs: &'a [u8],
}

impl<'a> Message<'a> {
    pub fn parse(plain: &'a [u8]) -> Result<Self, MleError> {
        let (&command, tlvs) = plain.split_first().ok_or(MleError::Malformed)?;
        // Every TLV has to be all there for the message to be read at all.
        let mut at = 0;
        while at < tlvs.len() {
            let length = usize::from(*tlvs.get(at + 1).ok_or(MleError::Malformed)?);
            at += 2 + length;
        }
        if at != tlvs.len() {
            return Err(MleError::Malformed);
        }
        Ok(Message { command, tlvs })
    }

    /// The first TLV of a type.
    pub fn get(&self, kind: u8) -> Option<&'a [u8]> {
        let mut at = 0;
        while at + 2 <= self.tlvs.len() {
            let length = usize::from(self.tlvs[at + 1]);
            if self.tlvs[at] == kind {
                return self.tlvs.get(at + 2..at + 2 + length);
            }
            at += 2 + length;
        }
        None
    }

    pub fn get_u16(&self, kind: u8) -> Option<u16> {
        Some(u16::from_be_bytes(self.get(kind)?.try_into().ok()?))
    }

    pub fn get_u32(&self, kind: u8) -> Option<u32> {
        Some(u32::from_be_bytes(self.get(kind)?.try_into().ok()?))
    }
}

/// The extended address a link-local address's interface identifier came from.
pub fn extended_of(link_local: Ipv6Addr) -> [u8; 8] {
    let mut ext = [0; 8];
    ext.copy_from_slice(&link_local.octets()[8..]);
    ext[0] ^= 0x02;
    ext
}

fn nonce(sender: [u8; 8], counter: u32) -> [u8; 13] {
    let mut n = [0; 13];
    n[..8].copy_from_slice(&sender);
    n[8..12].copy_from_slice(&counter.to_be_bytes());
    n[12] = SECURITY_LEVEL;
    n
}

fn aad(src: Ipv6Addr, dst: Ipv6Addr, aux: &[u8]) -> [u8; 32 + AUX_HEADER] {
    let mut a = [0; 32 + AUX_HEADER];
    a[..16].copy_from_slice(&src.octets());
    a[16..32].copy_from_slice(&dst.octets());
    a[32..].copy_from_slice(aux);
    a
}

/// Secures `plain`, a command and its TLVs, for UDP from `src` to `dst`, in place in `out`: the plain
/// message goes at `out[SECURE_HEADER..]` beforehand. Returns the UDP payload's length.
#[allow(clippy::too_many_arguments)]
pub fn seal(
    crypto: &impl Crypto,
    key: &[u8; 16],
    key_sequence: u32,
    counter: u32,
    src: Ipv6Addr,
    dst: Ipv6Addr,
    out: &mut [u8],
    plain_len: usize,
) -> Result<usize, MleError> {
    let total = SECURE_HEADER + plain_len + MIC_LEN;
    if out.len() < total {
        return Err(MleError::NoRoom);
    }
    out[0] = SUITE_SECURED;
    out[1] = SECURITY_CONTROL;
    out[2..6].copy_from_slice(&counter.to_le_bytes());
    out[6..10].copy_from_slice(&key_sequence.to_be_bytes());
    out[10] = (key_sequence & 0x7f) as u8 + 1;
    let a = aad(src, dst, &out[1..SECURE_HEADER]);
    let n = nonce(extended_of(src), counter);
    let (body, mic) = out[SECURE_HEADER..total].split_at_mut(plain_len);
    let mut tag = [0; MIC_LEN];
    crypto.ccm_seal(key, &n, &a, body, &mut tag);
    mic.copy_from_slice(&tag);
    Ok(total)
}

/// What a secured message says about itself before it's decrypted.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Secured {
    pub counter: u32,
    pub key_sequence: u32,
}

/// Reads a UDP payload's security, in place: checks the MIC under `key` and decrypts. `last` is the
/// highest frame counter heard from this sender, if any, and a counter no higher is a replay. Returns the
/// plain command and TLVs.
#[allow(clippy::too_many_arguments)]
pub fn open<'a>(
    crypto: &impl Crypto,
    key: &[u8; 16],
    key_sequence: u32,
    last: Option<u32>,
    src: Ipv6Addr,
    dst: Ipv6Addr,
    payload: &'a mut [u8],
) -> Result<(Secured, &'a [u8]), MleError> {
    if payload.len() < SECURE_HEADER + 1 + MIC_LEN {
        return Err(MleError::Malformed);
    }
    if payload[0] != SUITE_SECURED || payload[1] != SECURITY_CONTROL {
        return Err(MleError::Insecure);
    }
    let counter = u32::from_le_bytes([payload[2], payload[3], payload[4], payload[5]]);
    let sequence = u32::from_be_bytes([payload[6], payload[7], payload[8], payload[9]]);
    if sequence != key_sequence || payload[10] != (key_sequence & 0x7f) as u8 + 1 {
        return Err(MleError::WrongKey);
    }
    if last.is_some_and(|last| counter <= last) {
        return Err(MleError::Replayed);
    }
    let a = aad(src, dst, &payload[1..SECURE_HEADER]);
    let n = nonce(extended_of(src), counter);
    let end = payload.len() - MIC_LEN;
    let (body, mic) = payload[SECURE_HEADER..].split_at_mut(end - SECURE_HEADER);
    let mut tag = [0; MIC_LEN];
    tag.copy_from_slice(mic);
    if !crypto.ccm_open(key, &n, &a, body, &tag) {
        return Err(MleError::Unauthentic);
    }
    Ok((
        Secured {
            counter,
            key_sequence: sequence,
        },
        &payload[SECURE_HEADER..end],
    ))
}
