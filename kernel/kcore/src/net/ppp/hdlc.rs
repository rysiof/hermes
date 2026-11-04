//! RFC 1662's HDLC-like framing, in its asynchronous form: flags, octet stuffing with the
//! Async-Control-Character-Map, and the 16-bit FCS, with the address and control fields and the protocol
//! field compressed where LCP has said they may be.
//!
//! LCP's own packets always go with every control character escaped and nothing compressed, as RFC 1662
//! §7 has it, so that they get through whatever was negotiated before: [`encode`] does that itself.

pub const FLAG: u8 = 0x7e;
pub const ESCAPE: u8 = 0x7d;
const FLIP: u8 = 0x20;
const ADDRESS: u8 = 0xff;
const CONTROL: u8 = 0x03;
/// What the FCS starts at, and what it comes to over a frame and its own FCS when nothing's wrong.
pub const FCS_INIT: u16 = 0xffff;
pub const FCS_GOOD: u16 = 0xf0b8;
/// What's escaped before LCP says otherwise: every control character.
pub const DEFAULT_ACCM: u32 = 0xffff_ffff;
/// LCP's protocol number, whose packets are never compressed or sent with a negotiated map.
pub const PROTOCOL_LCP: u16 = 0xc021;

/// RFC 1662 §C.2's FCS-16, carried on from `fcs`: the CRC-CCITT polynomial, bit-reversed.
pub fn fcs16(mut fcs: u16, data: &[u8]) -> u16 {
    for byte in data {
        fcs ^= u16::from(*byte);
        for _ in 0..8 {
            fcs = if fcs & 1 != 0 { (fcs >> 1) ^ 0x8408 } else { fcs >> 1 };
        }
    }
    fcs
}

/// How frames are to be sent, from what LCP agreed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct TxConfig {
    /// The characters below 0x20 the far end wants escaped, a bit each.
    pub accm: u32,
    /// Leave out the address and control fields.
    pub acfc: bool,
    /// Send protocols below 0x100 in one byte.
    pub pfc: bool,
}

impl TxConfig {
    pub const DEFAULT: Self = Self {
        accm: DEFAULT_ACCM,
        acfc: false,
        pfc: false,
    };
}

struct Out<'a> {
    out: &'a mut [u8],
    at: usize,
    accm: u32,
    fcs: u16,
}

impl Out<'_> {
    fn raw(&mut self, byte: u8) -> Option<()> {
        *self.out.get_mut(self.at)? = byte;
        self.at += 1;
        Some(())
    }

    fn stuffed(&mut self, byte: u8) -> Option<()> {
        if byte == FLAG || byte == ESCAPE || (byte < 0x20 && self.accm & (1 << byte) != 0) {
            self.raw(ESCAPE)?;
            self.raw(byte ^ FLIP)
        } else {
            self.raw(byte)
        }
    }

    fn data(&mut self, byte: u8) -> Option<()> {
        self.fcs = fcs16(self.fcs, &[byte]);
        self.stuffed(byte)
    }
}

/// Writes a whole frame of `payload` for `protocol`, flags and all, and says how long it is: at most
/// `2 * (payload.len() + 6) + 2` bytes. `None` if `out` is too short.
pub fn encode(config: TxConfig, protocol: u16, payload: &[u8], out: &mut [u8]) -> Option<usize> {
    let config = if protocol == PROTOCOL_LCP {
        TxConfig::DEFAULT
    } else {
        config
    };
    let mut w = Out {
        out,
        at: 0,
        accm: config.accm,
        fcs: FCS_INIT,
    };
    w.raw(FLAG)?;
    if !config.acfc {
        w.data(ADDRESS)?;
        w.data(CONTROL)?;
    }
    let [high, low] = protocol.to_be_bytes();
    if !(config.pfc && high == 0) {
        w.data(high)?;
    }
    w.data(low)?;
    for byte in payload {
        w.data(*byte)?;
    }
    let [first, second] = (!w.fcs).to_le_bytes();
    w.stuffed(first)?;
    w.stuffed(second)?;
    w.raw(FLAG)?;
    Some(w.at)
}

/// What [`Decoder`] has counted going wrong.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct DecodeStats {
    pub good: u32,
    pub bad_fcs: u32,
    pub too_long: u32,
    /// Shorter than a protocol and an FCS, or aborted by an escape just before the flag.
    pub runt: u32,
}

/// Takes bytes as they come off the line and finds frames in them, checking each one's FCS.
pub struct Decoder<const N: usize> {
    buffer: [u8; N],
    length: usize,
    escaped: bool,
    overflowed: bool,
    /// Control characters the far end may have inserted, which RFC 1662 says to drop.
    pub rx_accm: u32,
    pub stats: DecodeStats,
}

impl<const N: usize> Default for Decoder<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> Decoder<N> {
    pub const fn new() -> Self {
        Self {
            buffer: [0; N],
            length: 0,
            escaped: false,
            overflowed: false,
            rx_accm: DEFAULT_ACCM,
            stats: DecodeStats {
                good: 0,
                bad_fcs: 0,
                too_long: 0,
                runt: 0,
            },
        }
    }

    /// Takes one byte. When it ends a good frame, says how long that is, without its FCS: see [`Self::frame`].
    pub fn push(&mut self, byte: u8) -> Option<usize> {
        if byte == FLAG {
            let length = core::mem::take(&mut self.length);
            let escaped = core::mem::take(&mut self.escaped);
            if core::mem::take(&mut self.overflowed) {
                self.stats.too_long += 1;
                return None;
            }
            if length == 0 {
                // Flags back to back, between frames.
                return None;
            }
            if escaped || length < 4 {
                self.stats.runt += 1;
                return None;
            }
            if fcs16(FCS_INIT, &self.buffer[..length]) != FCS_GOOD {
                self.stats.bad_fcs += 1;
                return None;
            }
            self.stats.good += 1;
            return Some(length - 2);
        }
        if byte < 0x20 && self.rx_accm & (1 << byte) != 0 {
            return None;
        }
        if byte == ESCAPE {
            self.escaped = true;
            return None;
        }
        let byte = if core::mem::take(&mut self.escaped) {
            byte ^ FLIP
        } else {
            byte
        };
        if self.length == N {
            self.overflowed = true;
            return None;
        }
        self.buffer[self.length] = byte;
        self.length += 1;
        None
    }

    /// The frame that [`Self::push`] just said was `length` long, from its address field or what's in its place.
    pub fn frame(&self, length: usize) -> &[u8] {
        &self.buffer[..length.min(N)]
    }
}

/// A frame's protocol and information field, whether or not its address, control and protocol fields
/// were compressed. `None` for what isn't a frame RFC 1662 has.
pub fn parse(frame: &[u8]) -> Option<(u16, &[u8])> {
    let rest = match frame {
        [ADDRESS, CONTROL, rest @ ..] => rest,
        [ADDRESS, ..] => return None,
        rest => rest,
    };
    // A protocol's last byte is odd and its first is even, which is how a compressed one is told apart.
    match rest {
        [low, rest @ ..] if low & 1 == 1 => Some((u16::from(*low), rest)),
        [high, low, rest @ ..] if low & 1 == 1 && high & 1 == 0 => Some((u16::from_be_bytes([*high, *low]), rest)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Rng;
    use std::vec::Vec;

    fn decode_all(bytes: &[u8]) -> (Vec<Vec<u8>>, DecodeStats) {
        let mut decoder = Decoder::<1600>::new();
        let mut frames = Vec::new();
        for byte in bytes {
            if let Some(length) = decoder.push(*byte) {
                frames.push(decoder.frame(length).to_vec());
            }
        }
        (frames, decoder.stats)
    }

    #[test]
    fn fcs_is_rfc_1662s() {
        // RFC 1662 §C.2: a frame and its complemented FCS, little end first, come to the good value.
        let data = [0xff, 0x03, 0xc0, 0x21, 0x01, 0x01, 0x00, 0x04];
        let fcs = !fcs16(FCS_INIT, &data);
        let mut whole = data.to_vec();
        whole.extend_from_slice(&fcs.to_le_bytes());
        assert_eq!(fcs16(FCS_INIT, &whole), FCS_GOOD);
        // The CRC-16/X-25 catalogue value of "123456789".
        assert_eq!(!fcs16(FCS_INIT, b"123456789"), 0x906e);
    }

    #[test]
    fn an_lcp_frame_ignores_what_was_negotiated() {
        // A Configure-Request with ACCM 0 and a magic number, as RFC 1661 §6 lays them out.
        let payload = [
            0x01, 0x01, 0x00, 0x0e, 0x02, 0x06, 0x00, 0x00, 0x00, 0x00, 0x05, 0x06, 0x12, 0x34, 0x56, 0x78,
        ];
        let mut out = [0; 128];
        let length = encode(
            TxConfig {
                accm: 0,
                acfc: true,
                pfc: true,
            },
            PROTOCOL_LCP,
            &payload,
            &mut out,
        )
        .unwrap();
        let wire = &out[..length];
        // LCP ignores what was negotiated: the address and control are there, and control characters escaped.
        assert_eq!(&wire[..4], &[FLAG, ADDRESS, ESCAPE, CONTROL ^ FLIP]);
        assert!(
            wire[1..length - 1].iter().all(|b| *b >= 0x20 || *b == FLAG),
            "{wire:02x?}"
        );
        let (frames, stats) = decode_all(wire);
        assert_eq!(stats.good, 1);
        assert_eq!(parse(&frames[0]), Some((PROTOCOL_LCP, &payload[..])));
    }

    #[test]
    fn compression_and_a_map_of_nothing() {
        let config = TxConfig {
            accm: 0,
            acfc: true,
            pfc: true,
        };
        let payload = [0x45, 0x00, 0x01, 0x7e, 0x7d, 0x11];
        let mut out = [0; 64];
        let length = encode(config, 0x0021, &payload, &mut out).unwrap();
        // Flag, protocol in one byte, the payload with only its flag and escape stuffed, FCS, flag.
        assert_eq!(&out[1..4], &[0x21, 0x45, 0x00]);
        assert_eq!(&out[4..10], &[0x01, ESCAPE, 0x5e, ESCAPE, 0x5d, 0x11]);
        let mut decoder = Decoder::<64>::new();
        decoder.rx_accm = 0;
        let found: Vec<usize> = out[..length].iter().filter_map(|b| decoder.push(*b)).collect();
        assert_eq!(parse(decoder.frame(found[0])), Some((0x0021, &payload[..])));
    }

    #[test]
    fn a_wrong_fcs_or_a_short_frame_is_dropped() {
        let mut out = [0; 64];
        let length = encode(TxConfig::DEFAULT, 0x0021, b"hello", &mut out).unwrap();
        for at in 1..length - 1 {
            for bit in 0..8 {
                let mut bad = out[..length].to_vec();
                bad[at] ^= 1 << bit;
                let (frames, _) = decode_all(&bad);
                // A flipped bit makes a flag or an escape sometimes, but never a good frame of the same thing.
                assert!(
                    frames.iter().all(|f| parse(f) != Some((0x0021, &b"hello"[..]))),
                    "byte {at} bit {bit}"
                );
            }
        }
        let (frames, stats) = decode_all(&[FLAG, 0x21, 0x01, FLAG]);
        assert!(frames.is_empty());
        assert_eq!(stats.runt, 1);
    }

    #[test]
    fn too_long_is_dropped_and_the_next_still_comes() {
        let mut decoder = Decoder::<8>::new();
        for byte in [FLAG, 0x41, 0x42, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49, FLAG] {
            assert_eq!(decoder.push(byte), None);
        }
        assert_eq!(decoder.stats.too_long, 1);
        let mut out = [0; 32];
        let length = encode(TxConfig::DEFAULT, 0x0021, b"ab", &mut out).unwrap();
        let found: Vec<usize> = out[..length].iter().filter_map(|b| decoder.push(*b)).collect();
        assert_eq!(found, [6]);
    }

    #[test]
    fn inserted_control_characters_are_dropped() {
        let mut out = [0; 64];
        let length = encode(TxConfig::DEFAULT, 0x0021, b"data", &mut out).unwrap();
        let mut noisy = Vec::new();
        for byte in &out[..length] {
            noisy.push(*byte);
            noisy.push(0x11);
        }
        let (frames, _) = decode_all(&noisy);
        assert_eq!(parse(&frames[0]), Some((0x0021, &b"data"[..])));
    }

    #[test]
    fn random_frames_round_trip_under_any_map() {
        let mut rng = Rng::new(7);
        for _ in 0..500 {
            let config = TxConfig {
                accm: rng.next() as u32,
                acfc: rng.below(2) == 1,
                pfc: rng.below(2) == 1,
            };
            let protocol = [0x0021u16, 0x8021, 0xc023, 0xc223, 0x0057][rng.pick(5)];
            let payload: Vec<u8> = (0..rng.pick(300)).map(|_| rng.next() as u8).collect();
            let mut out = [0; 1024];
            let length = encode(config, protocol, &payload, &mut out).unwrap();
            let mut decoder = Decoder::<1600>::new();
            decoder.rx_accm = 0;
            let frames: Vec<Vec<u8>> = out[..length]
                .iter()
                .filter_map(|b| decoder.push(*b).map(|l| decoder.frame(l).to_vec()))
                .collect();
            assert_eq!(frames.len(), 1);
            assert_eq!(parse(&frames[0]), Some((protocol, &payload[..])));
        }
    }
}
