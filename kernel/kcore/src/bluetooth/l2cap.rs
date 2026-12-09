//! L2CAP in basic mode on LE's fixed channels, Vol 3 Part A: frames put back together from ACL packets and cut into
//! them, and the LE signalling channel's codes: the connection parameter update, which is how a peripheral asks its
//! central for other parameters when the link layer can't, and the credit-based channels' of `coc`.

use super::Buf;

pub const CID_ATT: u16 = 0x0004;
pub const CID_SIGNALING: u16 = 0x0005;
pub const CID_SMP: u16 = 0x0006;

/// The longest frame put back together: an ATT MTU of this, less the header.
pub const MAX_FRAME: usize = 4 + 247;

/// LE signalling's codes, Vol 3 Part A 4.
pub mod sig {
    pub const COMMAND_REJECT: u8 = 0x01;
    pub const DISCONNECTION_REQUEST: u8 = 0x06;
    pub const DISCONNECTION_RESPONSE: u8 = 0x07;
    pub const CONNECTION_PARAMETER_UPDATE_REQUEST: u8 = 0x12;
    pub const CONNECTION_PARAMETER_UPDATE_RESPONSE: u8 = 0x13;
    pub const LE_CREDIT_BASED_CONNECTION_REQUEST: u8 = 0x14;
    pub const LE_CREDIT_BASED_CONNECTION_RESPONSE: u8 = 0x15;
    pub const FLOW_CONTROL_CREDIT_IND: u8 = 0x16;
    /// Command Reject's reasons, and the response's results.
    pub const NOT_UNDERSTOOD: u16 = 0x0000;
    pub const INVALID_CID: u16 = 0x0002;
    pub const ACCEPTED: u16 = 0x0000;
    pub const REJECTED: u16 = 0x0001;
    /// LE Credit Based Connection Response's results, 4.23.
    pub const SUCCESS: u16 = 0x0000;
    pub const SPSM_NOT_SUPPORTED: u16 = 0x0002;
    pub const NO_RESOURCES: u16 = 0x0004;
    pub const INVALID_SOURCE_CID: u16 = 0x0009;
    pub const SOURCE_CID_ALREADY_ALLOCATED: u16 = 0x000a;
    pub const UNACCEPTABLE_PARAMETERS: u16 = 0x000b;
}

/// Puts an L2CAP frame back together from the ACL packets it came in.
#[derive(Clone, Copy, Debug)]
pub struct Reassembler {
    frame: Buf<MAX_FRAME>,
    /// How long the frame's header says it is, once there's a header.
    expected: Option<usize>,
    /// Frames thrown away, too long or not begun.
    pub dropped: u32,
}

impl Default for Reassembler {
    fn default() -> Self {
        Self::new()
    }
}

impl Reassembler {
    pub const fn new() -> Self {
        Self {
            frame: Buf::new(),
            expected: None,
            dropped: 0,
        }
    }

    /// One ACL packet's data; `start` for the first of a frame. A whole frame, when there is one: its channel and
    /// payload.
    pub fn push(&mut self, start: bool, data: &[u8]) -> Option<(u16, &[u8])> {
        if start {
            if !self.frame.is_empty() {
                self.dropped += 1;
            }
            self.frame.clear();
            self.expected = None;
        } else if self.frame.is_empty() {
            // A continuation of nothing.
            self.dropped += 1;
            return None;
        }
        if !self.frame.extend(data) {
            self.dropped += 1;
            self.frame.clear();
            return None;
        }
        if self.expected.is_none() && self.frame.len >= 4 {
            let len = usize::from(u16::from_le_bytes([self.frame.data[0], self.frame.data[1]]));
            if 4 + len > MAX_FRAME {
                self.dropped += 1;
                self.frame.clear();
                return None;
            }
            self.expected = Some(4 + len);
        }
        match self.expected {
            Some(n) if self.frame.len == n => {
                self.frame.len = 0;
                self.expected = None;
                let cid = u16::from_le_bytes([self.frame.data[2], self.frame.data[3]]);
                Some((cid, &self.frame.data[4..n]))
            }
            Some(n) if self.frame.len > n => {
                // More than the header said.
                self.dropped += 1;
                self.frame.clear();
                self.expected = None;
                None
            }
            _ => None,
        }
    }
}

/// An L2CAP frame: its header and the payload.
pub fn frame(cid: u16, payload: &[u8]) -> Buf<MAX_FRAME> {
    let mut f = Buf::new();
    f.push_u16(payload.len() as u16);
    f.push_u16(cid);
    f.extend(payload);
    f
}

/// A signalling command: its code, identifier and data.
pub fn signal(code: u8, identifier: u8, data: &[u8]) -> Buf<32> {
    let mut s = Buf::new();
    s.push(code);
    s.push(identifier);
    s.push_u16(data.len() as u16);
    s.extend(data);
    s
}

/// A signalling command taken apart, if it's whole.
pub fn parse_signal(payload: &[u8]) -> Option<(u8, u8, &[u8])> {
    let (&[code, id, l0, l1], data) = payload.split_first_chunk::<4>()?;
    let len = usize::from(u16::from_le_bytes([l0, l1]));
    (data.len() >= len).then(|| (code, id, &data[..len]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_frame_in_three_packets_comes_back_whole() {
        let mut payload = [0u8; 60];
        for (i, b) in payload.iter_mut().enumerate() {
            *b = i as u8;
        }
        let f = frame(CID_ATT, &payload);
        let mut r = Reassembler::new();
        let chunks: std::vec::Vec<&[u8]> = f.as_slice().chunks(27).collect();
        assert_eq!(chunks.len(), 3);
        assert_eq!(r.push(true, chunks[0]), None);
        assert_eq!(r.push(false, chunks[1]), None);
        assert_eq!(r.push(false, chunks[2]), Some((CID_ATT, &payload[..])));
    }

    #[test]
    fn what_doesnt_fit_its_header_is_dropped() {
        let mut r = Reassembler::new();
        assert_eq!(r.push(false, &[1, 2, 3]), None, "a continuation of nothing");
        assert_eq!(r.push(true, &[2, 0, 4, 0, 1, 2, 3]), None, "longer than it says");
        assert_eq!(r.push(true, &[0xff, 0x7f, 4, 0]), None, "longer than any frame here");
        assert_eq!(r.dropped, 3);
        assert_eq!(r.push(true, &[1, 0, 5, 0, 9]), Some((CID_SIGNALING, &[9u8][..])));
    }

    #[test]
    fn signals_round_trip() {
        let s = signal(
            sig::CONNECTION_PARAMETER_UPDATE_REQUEST,
            7,
            &[24, 0, 40, 0, 0, 0, 42, 0],
        );
        assert_eq!(
            parse_signal(s.as_slice()),
            Some((0x12, 7, &[24u8, 0, 40, 0, 0, 0, 42, 0][..]))
        );
        assert_eq!(parse_signal(&[0x12, 7, 8, 0, 1]), None);
    }
}
