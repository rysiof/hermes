//! 3GPP TS 27.010's multiplexer in its basic option, after Zephyr's `modem_cmux`: one serial line carrying
//! several channels, DLCI 0 for control and the rest for AT commands and data, each a stream of UIH frames.
//!
//! A frame is a flag, an address (EA, C/R and the DLCI), a control field (the frame's type and its P/F bit),
//! a length of one or two bytes, the information, an FCS and a flag. The FCS is §5.2.1.6's CRC-8 over the
//! address, control and length alone for UIH, and over everything for other frames. A frame whose FCS is
//! wrong is dropped, and so is anything not between flags; nothing is ever retransmitted for UIH, so it's
//! for the layer above, such as PPP, to find what's lost.
//!
//! This end is the initiator, the TE: it opens DLCI 0 and then each channel with SABM, waits for UA, and
//! closes with DISC and then CLD on the control channel. The modem's MSC commands are answered.

pub const FLAG: u8 = 0xf9;
const EA: u8 = 0x01;
const CR: u8 = 0x02;
const PF: u8 = 0x10;
pub const SABM: u8 = 0x2f;
pub const UA: u8 = 0x63;
pub const DM: u8 = 0x0f;
pub const DISC: u8 = 0x43;
pub const UIH: u8 = 0xef;
pub const UI: u8 = 0x03;

/// Control channel messages' types, as in their first byte with EA set and C/R clear.
pub const MSG_MSC: u8 = 0xe1;
pub const MSG_CLD: u8 = 0xc1;
pub const MSG_TEST: u8 = 0x21;
pub const MSG_NSC: u8 = 0x11;
/// MSC's V.24 signals this end sends: EA, RTC, RTR and DV.
const V24_SIGNALS: u8 = 0x01 | 0x04 | 0x08 | 0x80;

/// T1, the time to wait for an answer to SABM or DISC, and N2, the most times to send either.
pub const T1_MS: u64 = 300;
pub const N2: u8 = 3;
/// The largest information field this end sends: 27.010's default N1 for the basic option.
pub const N1: usize = 127;

const fn crc_table() -> [u8; 256] {
    let mut table = [0; 256];
    let mut i = 0;
    while i < 256 {
        let mut crc = i as u8;
        let mut bit = 0;
        while bit < 8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0xe0 } else { crc >> 1 };
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
}

/// The reflected CRC-8 of x^8 + x^2 + x + 1, from §5.2.1.6.
const CRC: [u8; 256] = crc_table();
/// What the CRC comes to over the checked bytes and a good FCS.
const FCS_GOOD: u8 = 0xcf;

pub fn fcs(data: &[u8]) -> u8 {
    0xff - crc_run(0xff, data)
}

fn crc_run(mut crc: u8, data: &[u8]) -> u8 {
    for byte in data {
        crc = CRC[usize::from(crc ^ byte)];
    }
    crc
}

/// Writes one frame, and says how long it is. `None` if `out` is too short or the information too long for
/// two bytes of length.
pub fn encode(dlci: u8, command: bool, control: u8, information: &[u8], out: &mut [u8]) -> Option<usize> {
    let length = information.len();
    if length > 0x7fff {
        return None;
    }
    let header_len = if length > 127 { 4 } else { 3 };
    let total = 1 + header_len + length + 2;
    if out.len() < total {
        return None;
    }
    out[0] = FLAG;
    out[1] = (dlci << 2) | if command { CR } else { 0 } | EA;
    out[2] = control;
    if length > 127 {
        out[3] = ((length as u8) << 1) & 0xfe;
        out[4] = (length >> 7) as u8;
    } else {
        out[3] = ((length as u8) << 1) | EA;
    }
    let info_at = 1 + header_len;
    out[info_at..info_at + length].copy_from_slice(information);
    let checked_end = if control & !PF == UIH {
        info_at
    } else {
        info_at + length
    };
    out[info_at + length] = fcs(&out[1..checked_end]);
    out[total - 1] = FLAG;
    Some(total)
}

/// A frame as found on the line.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Frame<'a> {
    pub dlci: u8,
    pub cr: bool,
    /// Its type, without the P/F bit.
    pub kind: u8,
    pub pf: bool,
    pub information: &'a [u8],
}

/// What [`Decoder`] has counted.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct DecodeStats {
    pub good: u32,
    pub bad_fcs: u32,
    pub too_long: u32,
    pub malformed: u32,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Rx {
    /// Waiting for a flag, after which a frame can start.
    Sync,
    Address,
    Control,
    Length,
    Length2,
    Information,
    Fcs,
    End,
}

/// Finds frames in what comes off the line, a byte at a time. `N` is the longest information field kept.
pub struct Decoder<const N: usize> {
    state: Rx,
    header: [u8; 4],
    header_len: usize,
    length: usize,
    information: [u8; N],
    filled: usize,
    fcs: u8,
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
            state: Rx::Sync,
            header: [0; 4],
            header_len: 0,
            length: 0,
            information: [0; N],
            filled: 0,
            fcs: 0,
            stats: DecodeStats {
                good: 0,
                bad_fcs: 0,
                too_long: 0,
                malformed: 0,
            },
        }
    }

    /// Takes a byte, and returns the frame it ends, if it ends one that's good.
    pub fn push(&mut self, byte: u8) -> Option<Frame<'_>> {
        match self.state {
            Rx::Sync => {
                if byte == FLAG {
                    self.state = Rx::Address;
                }
            }
            Rx::Address => {
                // Flags between frames, or one frame's closing flag doubling as the next one's opening.
                if byte == FLAG {
                    return None;
                }
                if byte & EA == 0 {
                    self.stats.malformed += 1;
                    self.state = Rx::Sync;
                    return None;
                }
                self.header[0] = byte;
                self.header_len = 1;
                self.state = Rx::Control;
            }
            Rx::Control => {
                self.header[1] = byte;
                self.header_len = 2;
                self.state = Rx::Length;
            }
            Rx::Length => {
                self.header[2] = byte;
                self.header_len = 3;
                self.length = usize::from(byte >> 1);
                self.state = if byte & EA != 0 {
                    self.after_length()
                } else {
                    Rx::Length2
                };
            }
            Rx::Length2 => {
                self.header[3] = byte;
                self.header_len = 4;
                self.length |= usize::from(byte) << 7;
                self.state = self.after_length();
            }
            Rx::Information => {
                if self.filled < N {
                    self.information[self.filled] = byte;
                }
                self.filled += 1;
                if self.filled == self.length {
                    self.state = Rx::Fcs;
                }
            }
            Rx::Fcs => {
                self.fcs = byte;
                self.state = Rx::End;
            }
            Rx::End => {
                self.state = if byte == FLAG { Rx::Address } else { Rx::Sync };
                if byte != FLAG {
                    self.stats.malformed += 1;
                    return None;
                }
                return self.finish();
            }
        }
        None
    }

    fn after_length(&mut self) -> Rx {
        self.filled = 0;
        if self.length == 0 { Rx::Fcs } else { Rx::Information }
    }

    fn finish(&mut self) -> Option<Frame<'_>> {
        let control = self.header[1];
        let kind = control & !PF;
        let mut crc = crc_run(0xff, &self.header[..self.header_len]);
        if kind != UIH {
            crc = crc_run(crc, &self.information[..self.filled.min(N)]);
        }
        if crc_run(crc, &[self.fcs]) != FCS_GOOD {
            self.stats.bad_fcs += 1;
            return None;
        }
        if self.length > N {
            self.stats.too_long += 1;
            return None;
        }
        self.stats.good += 1;
        Some(Frame {
            dlci: self.header[0] >> 2,
            cr: self.header[0] & CR != 0,
            kind,
            pf: control & PF != 0,
            information: &self.information[..self.length],
        })
    }
}

/// How a channel stands.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DlcState {
    Closed,
    Opening {
        at: u64,
        tries: u8,
    },
    Open,
    Closing {
        at: u64,
        tries: u8,
    },
    /// The modem said DM, or didn't answer at all.
    Refused,
}

/// What came of the line's bytes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Event<'a> {
    Data {
        dlci: u8,
        data: &'a [u8],
    },
    Opened(u8),
    Closed(u8),
    /// The modem's modem status for a channel: its V.24 signals.
    Status {
        dlci: u8,
        signals: u8,
    },
}

type Out<'o> = &'o mut dyn FnMut(&[u8]);

/// The multiplexer's state: DLCI 0 and `DLCS - 1` channels after it. `N` is the longest frame taken.
pub struct Cmux<const DLCS: usize, const N: usize> {
    pub decoder: Decoder<N>,
    dlcs: [DlcState; DLCS],
}

impl<const DLCS: usize, const N: usize> Default for Cmux<DLCS, N> {
    fn default() -> Self {
        Self::new()
    }
}

fn send_frame(dlci: u8, command: bool, control: u8, information: &[u8], out: Out<'_>) {
    let mut frame = [0; N1 + 7];
    if let Some(length) = encode(dlci, command, control, information, &mut frame) {
        out(&frame[..length]);
    }
}

impl<const DLCS: usize, const N: usize> Cmux<DLCS, N> {
    pub const fn new() -> Self {
        Self {
            decoder: Decoder::new(),
            dlcs: [DlcState::Closed; DLCS],
        }
    }

    pub fn state(&self, dlci: u8) -> DlcState {
        self.dlcs.get(usize::from(dlci)).copied().unwrap_or(DlcState::Refused)
    }

    pub fn is_open(&self, dlci: u8) -> bool {
        self.state(dlci) == DlcState::Open
    }

    /// Asks for a channel, or with 0 for the multiplexer itself, which has to be open first.
    pub fn open(&mut self, dlci: u8, now: u64, out: Out<'_>) {
        if usize::from(dlci) >= DLCS || (dlci != 0 && self.dlcs[0] != DlcState::Open) {
            return;
        }
        self.dlcs[usize::from(dlci)] = DlcState::Opening {
            at: now + T1_MS,
            tries: 1,
        };
        send_frame(dlci, true, SABM | PF, &[], out);
    }

    /// Closes a channel, or with 0 the whole multiplexer, after its channels, by CLD then DISC.
    pub fn close(&mut self, dlci: u8, now: u64, out: Out<'_>) {
        let Some(state) = self.dlcs.get_mut(usize::from(dlci)) else {
            return;
        };
        *state = DlcState::Closing {
            at: now + T1_MS,
            tries: 1,
        };
        if dlci == 0 {
            send_frame(0, true, UIH, &[MSG_CLD | CR, EA], out);
        }
        send_frame(dlci, true, DISC | PF, &[], out);
    }

    /// The next time [`Self::poll`] has a retransmission to do.
    pub fn deadline(&self) -> Option<u64> {
        self.dlcs
            .iter()
            .filter_map(|s| match s {
                DlcState::Opening { at, .. } | DlcState::Closing { at, .. } => Some(*at),
                _ => None,
            })
            .min()
    }

    /// Sends SABM and DISC again after T1, up to N2 times in all.
    pub fn poll(&mut self, now: u64, out: Out<'_>) {
        for dlci in 0..DLCS {
            match self.dlcs[dlci] {
                DlcState::Opening { at, tries } if now >= at => {
                    self.dlcs[dlci] = if tries >= N2 {
                        DlcState::Refused
                    } else {
                        send_frame(dlci as u8, true, SABM | PF, &[], out);
                        DlcState::Opening {
                            at: now + T1_MS,
                            tries: tries + 1,
                        }
                    };
                }
                DlcState::Closing { at, tries } if now >= at => {
                    self.dlcs[dlci] = if tries >= N2 {
                        DlcState::Closed
                    } else {
                        send_frame(dlci as u8, true, DISC | PF, &[], out);
                        DlcState::Closing {
                            at: now + T1_MS,
                            tries: tries + 1,
                        }
                    };
                }
                _ => {}
            }
        }
    }

    /// Sends data on an open channel, in UIH frames of at most N1 bytes, and says how much went: none if
    /// it's not open.
    pub fn write(&mut self, dlci: u8, data: &[u8], out: Out<'_>) -> usize {
        if dlci == 0 || !self.is_open(dlci) {
            return 0;
        }
        for chunk in data.chunks(N1) {
            send_frame(dlci, true, UIH, chunk, out);
        }
        data.len()
    }

    /// Bytes from the line. Each channel's data and each change is given to `event`; answers go to `out`.
    pub fn input(&mut self, bytes: &[u8], out: Out<'_>, event: &mut dyn FnMut(Event<'_>)) {
        for byte in bytes {
            let mut copy = [0; N];
            let (dlci, kind, length) = match self.decoder.push(*byte) {
                Some(frame) => {
                    copy[..frame.information.len()].copy_from_slice(frame.information);
                    (frame.dlci, frame.kind, frame.information.len())
                }
                None => continue,
            };
            let information = &copy[..length];
            let index = usize::from(dlci);
            if index >= DLCS {
                // A channel this end never asked for: refuse anything that wants an answer.
                if kind == SABM {
                    send_frame(dlci, false, DM | PF, &[], out);
                }
                continue;
            }
            match kind {
                UA => match self.dlcs[index] {
                    DlcState::Opening { .. } => {
                        self.dlcs[index] = DlcState::Open;
                        if dlci != 0 {
                            // Tell the modem this end is ready on the channel, as Zephyr does.
                            let msc = [MSG_MSC | CR, (2 << 1) | EA, (dlci << 2) | CR | EA, V24_SIGNALS];
                            send_frame(0, true, UIH, &msc, out);
                        }
                        event(Event::Opened(dlci));
                    }
                    DlcState::Closing { .. } => {
                        self.dlcs[index] = DlcState::Closed;
                        if dlci == 0 {
                            self.dlcs.iter_mut().for_each(|s| *s = DlcState::Closed);
                        }
                        event(Event::Closed(dlci));
                    }
                    _ => {}
                },
                DM => {
                    let before = self.dlcs[index];
                    self.dlcs[index] = match before {
                        DlcState::Opening { .. } => DlcState::Refused,
                        _ => DlcState::Closed,
                    };
                    if before != DlcState::Closed {
                        event(Event::Closed(dlci));
                    }
                }
                DISC => {
                    // The modem closing a channel: agree, and say so.
                    send_frame(dlci, false, UA | PF, &[], out);
                    if self.dlcs[index] != DlcState::Closed {
                        self.dlcs[index] = DlcState::Closed;
                        event(Event::Closed(dlci));
                    }
                }
                // This end opens channels; the modem doesn't.
                SABM => send_frame(dlci, false, DM | PF, &[], out),
                UIH | UI if dlci == 0 => self.control(information, out, event),
                UIH | UI if self.dlcs[index] == DlcState::Open => event(Event::Data {
                    dlci,
                    data: information,
                }),
                _ => {}
            }
        }
    }

    fn control(&mut self, message: &[u8], out: Out<'_>, event: &mut dyn FnMut(Event<'_>)) {
        let [kind, length, rest @ ..] = message else {
            return;
        };
        let value = &rest[..usize::from(length >> 1).min(rest.len())];
        let command = kind & CR != 0;
        match kind & !CR {
            MSG_MSC => {
                if let [address, signals, ..] = value {
                    if command {
                        // A command is answered by the same message as a response.
                        let mut reply = [0; 8];
                        reply[0] = MSG_MSC | EA;
                        reply[1] = (value.len() as u8) << 1 | EA;
                        reply[2..2 + value.len().min(6)].copy_from_slice(&value[..value.len().min(6)]);
                        send_frame(0, true, UIH, &reply[..2 + value.len().min(6)], out);
                    }
                    event(Event::Status {
                        dlci: address >> 2,
                        signals: *signals,
                    });
                }
            }
            MSG_TEST if command => {
                let mut reply = [0; N1];
                let len = message.len().min(N1);
                reply[..len].copy_from_slice(&message[..len]);
                reply[0] &= !CR;
                send_frame(0, true, UIH, &reply[..len], out);
            }
            MSG_CLD if !command => {}
            _ if command => {
                // Not supported: say so with NSC, its type in the value.
                send_frame(0, true, UIH, &[MSG_NSC, (1 << 1) | EA, *kind], out);
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Rng;
    use std::string::String;
    use std::vec::Vec;

    fn frames(bytes: &[u8]) -> Vec<(u8, bool, u8, Vec<u8>)> {
        let mut decoder = Decoder::<512>::new();
        let mut found = Vec::new();
        for byte in bytes {
            if let Some(f) = decoder.push(*byte) {
                found.push((f.dlci, f.cr, f.kind | if f.pf { PF } else { 0 }, f.information.to_vec()));
            }
        }
        found
    }

    #[test]
    fn the_frames_everyone_knows() {
        // SABM on DLCI 0 and the modem's UA, byte for byte as every 27.010 trace starts.
        let mut out = [0; 16];
        let length = encode(0, true, SABM | PF, &[], &mut out).unwrap();
        assert_eq!(&out[..length], &[0xf9, 0x03, 0x3f, 0x01, 0x1c, 0xf9]);
        let length = encode(0, true, UA | PF, &[], &mut out).unwrap();
        assert_eq!(&out[..length], &[0xf9, 0x03, 0x73, 0x01, 0xd7, 0xf9]);
        assert_eq!(
            frames(&[0xf9, 0x03, 0x73, 0x01, 0xd7, 0xf9]),
            [(0, true, UA | PF, Vec::new())]
        );
    }

    #[test]
    fn uih_checks_only_its_header() {
        let mut out = [0; 64];
        let length = encode(2, true, UIH, b"AT\r", &mut out).unwrap();
        assert_eq!(out[4..7], *b"AT\r");
        assert_eq!(out[7], fcs(&out[1..4]));
        // So a change to its information still passes the FCS, as 27.010 means it to.
        let mut changed = out[..length].to_vec();
        changed[5] = b'X';
        assert_eq!(frames(&changed)[0].3, b"AX\r");
        // But not to its header.
        for at in 1..4 {
            let mut bad = out[..length].to_vec();
            bad[at] ^= 0x40;
            assert!(frames(&bad).is_empty(), "byte {at}");
        }
        // A SABM's FCS covers everything, there being nothing else.
        let length = encode(1, true, SABM | PF, &[], &mut out).unwrap();
        let mut bad = out[..length].to_vec();
        bad[4] ^= 1;
        assert!(frames(&bad).is_empty());
    }

    #[test]
    fn long_frames_and_noise_between() {
        let mut rng = Rng::new(27010);
        for _ in 0..300 {
            let data: Vec<u8> = (0..rng.pick(400)).map(|_| rng.next() as u8).collect();
            // DLCIs 62 and 63 are reserved: 62 as a response would make an address byte that is the flag.
            let dlci = rng.pick(61) as u8 + 1;
            let mut out = [0; 512];
            let length = encode(dlci, false, UIH, &data, &mut out).unwrap();
            // Noise with no flag in it: the basic option has no transparency, so a flag in noise can start a
            // frame whose length then swallows the real one, and only its FCS failing brings back sync.
            let mut line: Vec<u8> = (0..rng.pick(10)).map(|_| (rng.next() as u8) & 0x7f).collect();
            line.extend_from_slice(&out[..length]);
            line.extend_from_slice(&out[..length]);
            let found = frames(&line);
            // Noise before the first flag can eat at most the first copy, never the second.
            assert!(!found.is_empty() && found.len() <= 2);
            assert_eq!(found.last().unwrap(), &(dlci, false, UIH, data.clone()));
        }
    }

    fn modem_says(cmux: &mut Cmux<4, 256>, dlci: u8, control: u8, info: &[u8], sent: &mut Vec<u8>) -> Vec<String> {
        let mut out = [0; 300];
        let length = encode(dlci, dlci != 0 || control != UIH, control, info, &mut out).unwrap();
        let mut events = Vec::new();
        cmux.input(&out[..length], &mut |b| sent.extend_from_slice(b), &mut |e| {
            events.push(std::format!("{e:?}"))
        });
        events
    }

    #[test]
    fn opening_writing_and_closing() {
        let mut cmux = Cmux::<4, 256>::new();
        let mut sent = Vec::new();
        cmux.open(1, 0, &mut |b| sent.extend_from_slice(b));
        assert!(sent.is_empty(), "no channel before the multiplexer");
        cmux.open(0, 0, &mut |b| sent.extend_from_slice(b));
        assert_eq!(frames(&sent), [(0, true, SABM | PF, Vec::new())]);
        sent.clear();
        assert_eq!(modem_says(&mut cmux, 0, UA | PF, &[], &mut sent), ["Opened(0)"]);
        cmux.open(1, 0, &mut |b| sent.extend_from_slice(b));
        assert_eq!(
            cmux.write(1, b"AT\r", &mut |b| sent.extend_from_slice(b)),
            0,
            "not open yet"
        );
        sent.clear();
        assert_eq!(modem_says(&mut cmux, 1, UA | PF, &[], &mut sent), ["Opened(1)"]);
        // The MSC that says this end's ready.
        assert_eq!(frames(&sent), [(0, true, UIH, std::vec![0xe3, 0x05, 0x07, 0x8d])]);
        sent.clear();
        let long = [b'x'; 200];
        assert_eq!(cmux.write(1, &long, &mut |b| sent.extend_from_slice(b)), 200);
        let written = frames(&sent);
        assert_eq!(written.len(), 2);
        assert_eq!(written[0].3.len(), N1);
        assert_eq!(
            modem_says(&mut cmux, 1, UIH, b"OK\r\n", &mut sent),
            ["Data { dlci: 1, data: [79, 75, 13, 10] }"]
        );
        // Data for a channel that isn't open goes nowhere.
        assert!(modem_says(&mut cmux, 2, UIH, b"lost", &mut sent).is_empty());
        sent.clear();
        cmux.close(0, 0, &mut |b| sent.extend_from_slice(b));
        let closing = frames(&sent);
        assert_eq!(closing[0], (0, true, UIH, std::vec![0xc3, 0x01]));
        assert_eq!(closing[1], (0, true, DISC | PF, Vec::new()));
        assert_eq!(modem_says(&mut cmux, 0, UA | PF, &[], &mut sent), ["Closed(0)"]);
        assert!(!cmux.is_open(1));
    }

    #[test]
    fn sabm_again_after_t1_then_refused() {
        let mut cmux = Cmux::<2, 64>::new();
        let mut sent = Vec::new();
        cmux.open(0, 0, &mut |b| sent.extend_from_slice(b));
        let mut now = 0;
        while let Some(at) = cmux.deadline() {
            now = at;
            cmux.poll(now, &mut |b| sent.extend_from_slice(b));
        }
        assert_eq!(frames(&sent).len(), usize::from(N2));
        assert_eq!(now, u64::from(N2) * T1_MS);
        assert_eq!(cmux.state(0), DlcState::Refused);
        // A DM refuses at once.
        let mut other = Cmux::<4, 256>::new();
        other.open(0, 0, &mut |_| {});
        assert_eq!(modem_says(&mut other, 0, DM | PF, &[], &mut sent), ["Closed(0)"]);
        assert_eq!(other.state(0), DlcState::Refused);
    }

    #[test]
    fn the_modems_control_messages() {
        let mut cmux = Cmux::<4, 256>::new();
        let mut sent = Vec::new();
        cmux.open(0, 0, &mut |_| {});
        modem_says(&mut cmux, 0, UA | PF, &[], &mut sent);
        // Its MSC command is answered with the same as a response.
        let events = modem_says(&mut cmux, 0, UIH, &[0xe3, 0x05, 0x0b, 0x8d], &mut sent);
        assert_eq!(events, ["Status { dlci: 2, signals: 141 }"]);
        assert_eq!(frames(&sent), [(0, true, UIH, std::vec![0xe1, 0x05, 0x0b, 0x8d])]);
        sent.clear();
        // What it doesn't know is answered by NSC.
        modem_says(&mut cmux, 0, UIH, &[0x83, 0x01], &mut sent);
        assert_eq!(frames(&sent), [(0, true, UIH, std::vec![MSG_NSC, 0x03, 0x83])]);
        sent.clear();
        // It may not open channels itself, nor ones past what this end has.
        modem_says(&mut cmux, 3, SABM | PF, &[], &mut sent);
        modem_says(&mut cmux, 9, SABM | PF, &[], &mut sent);
        let refusals = frames(&sent);
        assert_eq!(refusals.len(), 2);
        assert!(refusals.iter().all(|f| f.2 == DM | PF));
    }
}
