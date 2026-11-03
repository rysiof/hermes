//! MAVLink, the protocol between a drone and its ground station, after its specification at mavlink.io:
//! frames of version 2, and version 1's on the way in, from a stream of bytes that may have anything else in
//! it, with what each frame's CRC and signature say about it.
//!
//! ```ignore
//! let mut me = Sender::new(1, 1);
//! let mut frame = [0; MAX_FRAME];
//! let length = me.frame(&Heartbeat { mav_type: 2, ..Default::default() }, &mut frame);
//!
//! let mut parser = Parser::new();
//! parser.feed(&frame[..length], |frame| {
//!     if let Ok(frame) = frame && let Some(MavMessage::Heartbeat(beat)) = frame.message() { ... }
//! });
//! ```
//!
//! A frame's CRC is CRC-16/MCRF4XX over everything after its start byte and then one more byte, the
//! message's CRC_EXTRA, which is a hash of its definition: two ends whose definitions differ get CRC errors
//! rather than each other's fields. So a frame of a message this doesn't know can't be checked. By default
//! it's refused like one with a bad CRC, and the stream searched again from the byte after its start, as its
//! length can't be believed either. [`Parser::accept_unknown`] passes them on unchecked, for something that
//! only forwards frames.
//!
//! Version 2 leaves a payload's trailing zero bytes off, and adds fields at the end of a message as
//! extensions, which an older sender doesn't send. Both come back as zeros: [`Message::from_payload`].
//!
//! Signing is version 2's: a frame with incompatibility flag 1 ends in 13 more bytes, a link ID, a
//! timestamp of 48 bits in 10 us since 2015, and the first 48 bits of SHA-256 over a secret key of 32 bytes
//! and the whole frame up to them. A timestamp no later than the last one from that link, system and
//! component is a replay. There's no way here of agreeing a key, and the timestamp isn't held to a clock,
//! which the specification asks for once one is known.

mod messages;
pub mod sha256;

pub use messages::*;

use crate::crc::crc16_ccitt;

pub const STX_V1: u8 = 0xfe;
pub const STX_V2: u8 = 0xfd;
pub const MAX_PAYLOAD: usize = 255;
pub const SIGNATURE_LEN: usize = 13;
const HEADER_V1: usize = 6;
const HEADER_V2: usize = 10;
/// The longest a frame can be: version 2's header, payload, CRC and signature.
pub const MAX_FRAME: usize = HEADER_V2 + MAX_PAYLOAD + 2 + SIGNATURE_LEN;
/// The one incompatibility flag there is: the frame's signed.
pub const INCOMPAT_SIGNED: u8 = 0x01;

/// A message, as `tools/mavgen` makes each from MAVLink's XML.
pub trait Message: Sized {
    const ID: u32;
    const NAME: &'static str;
    /// What's mixed into the CRC, from the message's definition.
    const CRC_EXTRA: u8;
    /// Its payload with every extension.
    const LEN: usize;
    /// Its payload without them, which is all version 1 has.
    const BASE_LEN: usize;

    /// Writes all `LEN` bytes of its payload.
    fn encode(&self, out: &mut [u8]);
    /// Reads it from all `LEN` bytes of a payload.
    fn decode(payload: &[u8]) -> Self;

    /// Reads it from a payload of any length: what's missing is zero, and what's more than this knows
    /// about, from a sender with later extensions, is left.
    fn from_payload(payload: &[u8]) -> Self {
        let mut whole = [0; MAX_PAYLOAD];
        let length = payload.len().min(Self::LEN);
        whole[..length].copy_from_slice(&payload[..length]);
        Self::decode(&whole[..Self::LEN])
    }
}

mod wire {
    pub(super) fn bytes<const N: usize>(payload: &[u8], at: usize) -> [u8; N] {
        let mut out = [0; N];
        out.copy_from_slice(&payload[at..at + N]);
        out
    }
}

/// CRC-16/MCRF4XX, which MAVLink calls X.25's: CRC-CCITT reflected, from 0xffff, with no final step.
pub fn crc(data: &[u8]) -> u16 {
    crc16_ccitt(0xffff, data)
}

/// A frame's CRC: of what's after its start byte, up to its CRC, and then CRC_EXTRA.
pub fn frame_crc(covered: &[u8], crc_extra: u8) -> u16 {
    crc16_ccitt(crc(covered), &[crc_extra])
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Version {
    V1,
    V2,
}

/// What a signed frame ends with.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Signature {
    pub link_id: u8,
    /// In 10 us since 2015-01-01, 48 bits of it.
    pub timestamp: u64,
    pub value: [u8; 6],
}

/// A frame that's arrived whole, its CRC right.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Frame<'a> {
    pub version: Version,
    pub incompat_flags: u8,
    pub compat_flags: u8,
    pub sequence: u8,
    pub system_id: u8,
    pub component_id: u8,
    pub message_id: u32,
    /// As it came, which in version 2 may be cut short.
    pub payload: &'a [u8],
    pub signature: Option<Signature>,
    /// False for a message whose CRC_EXTRA isn't known, which [`Parser::accept_unknown`] lets through.
    pub crc_checked: bool,
    /// True if its signature was checked against a key and found right.
    pub signature_checked: bool,
    /// All of it, start byte to signature.
    pub bytes: &'a [u8],
}

impl Frame<'_> {
    /// The message, if it's one of those in [`messages`], with what was cut short or left out as zero.
    pub fn message(&self) -> Option<MavMessage> {
        MavMessage::parse(self.message_id, self.payload)
    }
}

/// Why something that started like a frame wasn't one that can be taken.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FrameError {
    /// Its CRC's wrong. It may never have been a frame, so the bytes after its start are searched again.
    Crc { message_id: u32 },
    /// A message whose CRC_EXTRA isn't known, so its CRC can't be checked. Searched again, as for a bad CRC.
    UnknownMessage { message_id: u32 },
    /// An incompatibility flag this doesn't know, which the specification says to drop it for.
    Incompatible { flags: u8 },
    /// Signed, with a key here, and the signature's wrong.
    BadSignature,
    /// Signed, rightly, with a timestamp no later than the last from the same link, system and component.
    Replay,
    /// Not signed, where [`Signing::require`] says it has to be.
    Unsigned,
}

/// What a parser does with signatures.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Signing {
    pub key: [u8; 32],
    /// Refuse frames that aren't signed.
    pub require: bool,
}

/// What's been seen.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct ParserStats {
    pub frames: u32,
    pub crc_errors: u32,
    pub unknown: u32,
    pub signature_errors: u32,
    /// Bytes that weren't the start of anything, or were the start of something refused.
    pub skipped: u32,
}

const STREAMS: usize = 8;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Stream {
    link_id: u8,
    system_id: u8,
    component_id: u8,
    timestamp: u64,
}

/// Frames out of a stream of bytes. Garbage between them, and frames refused, cost only the frames they
/// hide: the search starts again from the byte after anything refused for its CRC.
pub struct Parser {
    buf: [u8; MAX_FRAME],
    len: usize,
    /// How much of `buf` the last thing returned took, to go once it's no longer borrowed.
    consumed: usize,
    accept_unknown: bool,
    signing: Option<Signing>,
    streams: [Option<Stream>; STREAMS],
    next_stream: usize,
    stats: ParserStats,
}

impl Default for Parser {
    fn default() -> Self {
        Self::new()
    }
}

impl Parser {
    pub const fn new() -> Self {
        Self {
            buf: [0; MAX_FRAME],
            len: 0,
            consumed: 0,
            accept_unknown: false,
            signing: None,
            streams: [None; STREAMS],
            next_stream: 0,
            stats: ParserStats {
                frames: 0,
                crc_errors: 0,
                unknown: 0,
                signature_errors: 0,
                skipped: 0,
            },
        }
    }

    /// Passes on frames of messages this doesn't know, unchecked, rather than refusing them.
    pub fn accept_unknown(&mut self, accept: bool) {
        self.accept_unknown = accept;
    }

    pub fn set_signing(&mut self, signing: Option<Signing>) {
        self.signing = signing;
    }

    pub fn stats(&self) -> ParserStats {
        self.stats
    }

    /// Takes in a byte, and says what that finished, if anything. Something refused can leave a frame
    /// already whole behind it, so after anything's returned, [`Parser::pending`] has to be asked until it
    /// says there's nothing: [`Parser::feed`] does both.
    pub fn push(&mut self, byte: u8) -> Option<Result<Frame<'_>, FrameError>> {
        self.discard_consumed();
        self.buf[self.len] = byte;
        self.len += 1;
        self.step()
    }

    /// What's whole in what's been taken in already.
    pub fn pending(&mut self) -> Option<Result<Frame<'_>, FrameError>> {
        self.discard_consumed();
        self.step()
    }

    /// Takes in all of `data`, calling `each` for every frame and refusal.
    pub fn feed(&mut self, data: &[u8], mut each: impl FnMut(Result<Frame<'_>, FrameError>)) {
        for &byte in data {
            let mut first = true;
            loop {
                let event = if first { self.push(byte) } else { self.pending() };
                first = false;
                match event {
                    Some(event) => each(event),
                    None => break,
                }
            }
        }
    }

    fn discard_consumed(&mut self) {
        if self.consumed > 0 {
            self.buf.copy_within(self.consumed..self.len, 0);
            self.len -= self.consumed;
            self.consumed = 0;
        }
    }

    /// How long the frame starting the buffer is, once enough of its header's there to say.
    fn needed(&self) -> Option<usize> {
        match self.buf[0] {
            STX_V2 if self.len >= 3 => {
                let signature = if self.buf[2] & INCOMPAT_SIGNED != 0 {
                    SIGNATURE_LEN
                } else {
                    0
                };
                Some(HEADER_V2 + usize::from(self.buf[1]) + 2 + signature)
            }
            STX_V1 if self.len >= 2 => Some(HEADER_V1 + usize::from(self.buf[1]) + 2),
            _ => None,
        }
    }

    fn step(&mut self) -> Option<Result<Frame<'_>, FrameError>> {
        let start = self.buf[..self.len]
            .iter()
            .position(|&byte| byte == STX_V1 || byte == STX_V2)
            .unwrap_or(self.len);
        if start > 0 {
            self.stats.skipped += start as u32;
            self.buf.copy_within(start..self.len, 0);
            self.len -= start;
        }
        let needed = self.needed()?;
        if self.len < needed {
            return None;
        }
        match self.check(needed) {
            Ok(checks) => {
                self.consumed = needed;
                self.stats.frames += 1;
                Some(Ok(self.frame(needed, checks)))
            }
            Err((error, whole)) => {
                // A frame whose CRC was right was a frame, and its bytes are its. Otherwise only its start goes.
                self.consumed = if whole { needed } else { 1 };
                self.stats.skipped += self.consumed as u32;
                Some(Err(error))
            }
        }
    }

    /// Whether the frame in `buf[..length]` can be taken: if so, whether its CRC and signature were checked,
    /// and if not, why, and whether it was a frame all the same.
    fn check(&mut self, length: usize) -> Result<(bool, bool), (FrameError, bool)> {
        let (header, message_id) = match self.buf[0] {
            STX_V2 => (
                HEADER_V2,
                u32::from(self.buf[7]) | u32::from(self.buf[8]) << 8 | u32::from(self.buf[9]) << 16,
            ),
            _ => (HEADER_V1, u32::from(self.buf[5])),
        };
        let payload_end = header + usize::from(self.buf[1]);
        let crc_checked = match crc_extra(message_id) {
            Some(extra) => {
                let sent = u16::from_le_bytes([self.buf[payload_end], self.buf[payload_end + 1]]);
                if frame_crc(&self.buf[1..payload_end], extra) != sent {
                    self.stats.crc_errors += 1;
                    return Err((FrameError::Crc { message_id }, false));
                }
                true
            }
            None if self.accept_unknown => false,
            None => {
                self.stats.unknown += 1;
                return Err((FrameError::UnknownMessage { message_id }, false));
            }
        };
        if header == HEADER_V1 {
            return Ok((crc_checked, false));
        }
        let flags = self.buf[2];
        if flags & !INCOMPAT_SIGNED != 0 {
            return Err((FrameError::Incompatible { flags }, true));
        }
        let signed = flags & INCOMPAT_SIGNED != 0;
        let Some(signing) = self.signing else {
            return Ok((crc_checked, false));
        };
        if !signed {
            return if signing.require {
                self.stats.signature_errors += 1;
                Err((FrameError::Unsigned, true))
            } else {
                Ok((crc_checked, false))
            };
        }
        let signature = parse_signature(&self.buf[payload_end + 2..length]);
        let hash = sha256::sha256(&[&signing.key, &self.buf[..length - 6]]);
        if hash[..6] != signature.value {
            self.stats.signature_errors += 1;
            return Err((FrameError::BadSignature, true));
        }
        if !self.note_timestamp(signature) {
            self.stats.signature_errors += 1;
            return Err((FrameError::Replay, true));
        }
        Ok((crc_checked, true))
    }

    /// Keeps the latest timestamp of a link, system and component. False if this one's no later.
    fn note_timestamp(&mut self, signature: Signature) -> bool {
        let (system_id, component_id) = (self.buf[5], self.buf[6]);
        let same = |stream: &Stream| {
            stream.link_id == signature.link_id && stream.system_id == system_id && stream.component_id == component_id
        };
        if let Some(stream) = self.streams.iter_mut().flatten().find(|stream| same(stream)) {
            if signature.timestamp <= stream.timestamp {
                return false;
            }
            stream.timestamp = signature.timestamp;
            return true;
        }
        // A new stream's first timestamp is believed. With no room, the oldest-made goes.
        self.streams[self.next_stream] = Some(Stream {
            link_id: signature.link_id,
            system_id,
            component_id,
            timestamp: signature.timestamp,
        });
        self.next_stream = (self.next_stream + 1) % STREAMS;
        true
    }

    fn frame(&self, length: usize, (crc_checked, signature_checked): (bool, bool)) -> Frame<'_> {
        let bytes = &self.buf[..length];
        let payload_length = usize::from(bytes[1]);
        if bytes[0] == STX_V1 {
            return Frame {
                version: Version::V1,
                incompat_flags: 0,
                compat_flags: 0,
                sequence: bytes[2],
                system_id: bytes[3],
                component_id: bytes[4],
                message_id: u32::from(bytes[5]),
                payload: &bytes[HEADER_V1..HEADER_V1 + payload_length],
                signature: None,
                crc_checked,
                signature_checked,
                bytes,
            };
        }
        let payload_end = HEADER_V2 + payload_length;
        Frame {
            version: Version::V2,
            incompat_flags: bytes[2],
            compat_flags: bytes[3],
            sequence: bytes[4],
            system_id: bytes[5],
            component_id: bytes[6],
            message_id: u32::from(bytes[7]) | u32::from(bytes[8]) << 8 | u32::from(bytes[9]) << 16,
            payload: &bytes[HEADER_V2..payload_end],
            signature: (bytes[2] & INCOMPAT_SIGNED != 0).then(|| parse_signature(&bytes[payload_end + 2..])),
            crc_checked,
            signature_checked,
            bytes,
        }
    }
}

fn parse_signature(bytes: &[u8]) -> Signature {
    let mut timestamp = [0; 8];
    timestamp[..6].copy_from_slice(&bytes[1..7]);
    let mut value = [0; 6];
    value.copy_from_slice(&bytes[7..13]);
    Signature {
        link_id: bytes[0],
        timestamp: u64::from_le_bytes(timestamp),
        value,
    }
}

/// What's being signed with, and the timestamp of the last frame signed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct SignWith {
    key: [u8; 32],
    link_id: u8,
    timestamp: u64,
}

/// Frames from one system and component, numbered in turn, in version 2.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Sender {
    pub system_id: u8,
    pub component_id: u8,
    sequence: u8,
    signing: Option<SignWith>,
}

impl Sender {
    pub const fn new(system_id: u8, component_id: u8) -> Self {
        Self {
            system_id,
            component_id,
            sequence: 0,
            signing: None,
        }
    }

    /// Signs every frame from now on, with timestamps starting after `timestamp`.
    pub fn sign(&mut self, key: [u8; 32], link_id: u8, timestamp: u64) {
        self.signing = Some(SignWith {
            key,
            link_id,
            timestamp,
        });
    }

    /// Moves the signing timestamp on to `now`, if that's later: each frame takes the one after the last,
    /// which only needs this if there's a clock to keep to.
    pub fn advance_timestamp(&mut self, now: u64) {
        if let Some(signing) = &mut self.signing {
            signing.timestamp = signing.timestamp.max(now);
        }
    }

    /// The sequence number the next frame gets.
    pub fn sequence(&self) -> u8 {
        self.sequence
    }

    /// Makes a frame of `message` in `out`, and returns how long it is.
    pub fn frame<M: Message>(&mut self, message: &M, out: &mut [u8; MAX_FRAME]) -> usize {
        let mut payload = [0; MAX_PAYLOAD];
        message.encode(&mut payload[..M::LEN]);
        self.frame_raw(M::ID, M::CRC_EXTRA, &payload[..M::LEN], out)
    }

    /// Makes a frame of any payload, given what its message mixes into the CRC. Trailing zeros are left
    /// off, apart from the first byte, which never is.
    pub fn frame_raw(&mut self, message_id: u32, crc_extra: u8, payload: &[u8], out: &mut [u8; MAX_FRAME]) -> usize {
        let payload = &payload[..payload.len().min(MAX_PAYLOAD)];
        let length = payload
            .iter()
            .rposition(|&byte| byte != 0)
            .map_or(1, |last| last + 1)
            .min(payload.len());
        let id = message_id.to_le_bytes();
        out[..HEADER_V2].copy_from_slice(&[
            STX_V2,
            length as u8,
            if self.signing.is_some() { INCOMPAT_SIGNED } else { 0 },
            0,
            self.sequence,
            self.system_id,
            self.component_id,
            id[0],
            id[1],
            id[2],
        ]);
        self.sequence = self.sequence.wrapping_add(1);
        let payload_end = HEADER_V2 + length;
        out[HEADER_V2..payload_end].copy_from_slice(&payload[..length]);
        let crc = frame_crc(&out[1..payload_end], crc_extra);
        out[payload_end..payload_end + 2].copy_from_slice(&crc.to_le_bytes());
        let Some(signing) = &mut self.signing else {
            return payload_end + 2;
        };
        signing.timestamp += 1;
        let signature = payload_end + 2;
        out[signature] = signing.link_id;
        out[signature + 1..signature + 7].copy_from_slice(&signing.timestamp.to_le_bytes()[..6]);
        let hash = sha256::sha256(&[&signing.key, &out[..signature + 7]]);
        out[signature + 7..signature + SIGNATURE_LEN].copy_from_slice(&hash[..6]);
        signature + SIGNATURE_LEN
    }
}

/// What's been seen of one system and component's sequence numbers.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Link {
    pub system_id: u8,
    pub component_id: u8,
    pub received: u32,
    /// Frames that never came, by the gaps in their numbers.
    pub lost: u32,
    last: u8,
}

/// Loss on each of up to `N` senders, by the sequence numbers of their frames. A number that's gone back,
/// as from a sender that's restarted, counts as that many lost: the specification has no way of telling.
pub struct Sequences<const N: usize> {
    links: [Option<Link>; N],
}

impl<const N: usize> Default for Sequences<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> Sequences<N> {
    pub const fn new() -> Self {
        Self { links: [None; N] }
    }

    /// Notes a frame, and returns how many were lost just before it. A sender beyond the `N` is only
    /// counted once there's room.
    pub fn record(&mut self, frame: &Frame<'_>) -> u32 {
        let (system_id, component_id) = (frame.system_id, frame.component_id);
        if let Some(link) = self
            .links
            .iter_mut()
            .flatten()
            .find(|link| link.system_id == system_id && link.component_id == component_id)
        {
            let lost = u32::from(frame.sequence.wrapping_sub(link.last).wrapping_sub(1));
            link.lost += lost;
            link.received += 1;
            link.last = frame.sequence;
            return lost;
        }
        if let Some(slot) = self.links.iter_mut().find(|slot| slot.is_none()) {
            *slot = Some(Link {
                system_id,
                component_id,
                received: 1,
                lost: 0,
                last: frame.sequence,
            });
        }
        0
    }

    pub fn link(&self, system_id: u8, component_id: u8) -> Option<Link> {
        self.links
            .iter()
            .flatten()
            .find(|link| link.system_id == system_id && link.component_id == component_id)
            .copied()
    }
}

#[cfg(test)]
mod tests;
