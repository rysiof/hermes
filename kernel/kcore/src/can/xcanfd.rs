//! Xilinx's CANFD controller, as on Versal (AMD's PG223 and the Versal TRM): 32 transmit buffers, a
//! receive FIFO of buffers of up to 64 bytes, 32 acceptance filters, and a free-running timestamp.
//!
//! One transmit buffer is used, as frames go one at a time, and one filter, left open, as `FilterTable`
//! decides what's kept: with all of them off, this controller keeps nothing at all. Words are laid out
//! as for Xilinx's classic controller, the first data byte at the top of a word. QEMU's model holds
//! the same layout both ways, and its own reading of the identifier, so frames between its two are
//! as they would be between real ones. What it doesn't model is said in `docs/DESIGN.md`.

use super::xcan::id_word;
use super::{CanChip, CanError, Capabilities, ErrorCounts, Frame, Id, Mode, State, Timing, dlc_to_len, len_to_dlc};
use crate::regs::Regs;

pub const SRR: usize = 0x00;
pub const MSR: usize = 0x04;
pub const BRPR: usize = 0x08;
pub const BTR: usize = 0x0c;
pub const ECR: usize = 0x10;
pub const SR: usize = 0x18;
pub const ISR: usize = 0x1c;
pub const IER: usize = 0x20;
pub const ICR: usize = 0x24;
pub const DP_BRPR: usize = 0x88;
pub const DP_BTR: usize = 0x8c;
pub const TRR: usize = 0x90;
pub const TCR: usize = 0x98;
pub const AFR: usize = 0xe0;
pub const FSR: usize = 0xe8;
/// Transmit buffer `n` is at `TB + n * BUFFER`, receive buffer `n` at `RB + n * BUFFER`: an identifier,
/// a length and sixteen words of data each.
pub const TB: usize = 0x100;
pub const RB: usize = 0x2100;
pub const BUFFER: usize = 0x48;
/// Filter `n`'s mask and identifier are at `AFMR + n * 8` and `AFIR + n * 8`.
pub const AFMR: usize = 0xa00;
pub const AFIR: usize = 0xa04;

const SRR_SRST: u32 = 1 << 0;
const SRR_CEN: u32 = 1 << 1;
const MSR_LBACK: u32 = 1 << 1;
const MSR_SNOOP: u32 = 1 << 2;

const SR_CONFIG: u32 = 1 << 0;
const SR_ERRWRN: u32 = 1 << 6;
const SR_ESTAT_SHIFT: u32 = 7;
const ESTAT_ERROR_ACTIVE: u32 = 1;
const ESTAT_BUS_OFF: u32 = 2;
const ESTAT_ERROR_PASSIVE: u32 = 3;

pub const INT_TXOK: u32 = 1 << 1;
pub const INT_RXOK: u32 = 1 << 4;
pub const INT_RXFOFLW: u32 = 1 << 6;
pub const INT_ERROR: u32 = 1 << 8;
pub const INT_BSOFF: u32 = 1 << 9;

pub const DLC_SHIFT: u32 = 28;
pub const DLC_FDF: u32 = 1 << 27;
pub const DLC_BRS: u32 = 1 << 26;
pub const DLC_ESI: u32 = 1 << 25;
const DLC_TIMESTAMP: u32 = 0xffff;

pub const FSR_FL_SHIFT: u32 = 8;
pub const FSR_FL_MASK: u32 = 0x7f;
pub const FSR_IRI: u32 = 1 << 7;
pub const FSR_RI_MASK: u32 = 0x3f;

/// The arbitration phase: 8 bits of the first segment, 7 of the second and of the jump width.
pub const TIMING_MIN: Timing = Timing {
    sjw: 1,
    prop: 0,
    phase1: 1,
    phase2: 1,
    prescaler: 1,
};
pub const TIMING_MAX: Timing = Timing {
    sjw: 128,
    prop: 0,
    phase1: 256,
    phase2: 128,
    prescaler: 256,
};
/// The data phase: 5, 4 and 4 bits.
pub const DATA_TIMING_MAX: Timing = Timing {
    sjw: 16,
    prop: 0,
    phase1: 32,
    phase2: 16,
    prescaler: 256,
};

const POLLS: u32 = 1_000_000;

pub struct XcanFd<R> {
    regs: R,
    mode: Mode,
    fd: bool,
    timing: Option<Timing>,
    data_timing: Option<Timing>,
    interrupts: u32,
    /// How many buffers its receive FIFO has, which is how far the read index goes.
    rx_depth: u32,
}

/// The two words that say what a frame is, as the controller has them.
pub fn header_words(frame: &Frame) -> (u32, u32) {
    let mut dlc = u32::from(frame.dlc()) << DLC_SHIFT;
    if frame.is_fd() {
        dlc |= DLC_FDF;
        if frame.brs() {
            dlc |= DLC_BRS;
        }
    }
    (id_word(frame), dlc)
}

/// A frame from what the controller has in a buffer: its identifier, its length, and as much of its
/// data as that says.
pub fn frame_from(id: u32, dlc: u32, data: &[u32]) -> Result<Frame, CanError> {
    let code = (dlc >> DLC_SHIFT) as u8;
    let fd = dlc & DLC_FDF != 0;
    let extended = id & (1 << 19) != 0;
    let identifier = if extended {
        Id::Extended((id >> 21) << 18 | (id >> 1) & 0x3_ffff)
    } else {
        Id::Standard((id >> 21) as u16)
    };
    let remote = !fd && if extended { id & 1 != 0 } else { id & (1 << 20) != 0 };
    let len = if fd { dlc_to_len(code) } else { usize::from(code.min(8)) };
    let mut bytes = [0; 64];
    for (at, byte) in bytes[..len].iter_mut().enumerate() {
        *byte = (data[at / 4] >> (24 - 8 * (at % 4))) as u8;
    }
    let frame = if remote {
        Frame::remote(identifier, len as u8)
    } else if fd {
        let frame = Frame::fd(identifier, &bytes[..len])?;
        let frame = if dlc & DLC_BRS != 0 { frame.with_brs()? } else { frame };
        if dlc & DLC_ESI != 0 {
            frame.with_esi()
        } else {
            Ok(frame)
        }
    } else {
        Frame::data(identifier, &bytes[..len])
    };
    frame
        .map(|frame| frame.with_timestamp((dlc & DLC_TIMESTAMP) as u16))
        .map_err(|_| CanError::Device)
}

/// A frame's data as the controller's words, first byte at the top, and how many words it takes.
pub fn data_words(frame: &Frame) -> ([u32; 16], usize) {
    let mut words = [0u32; 16];
    for (at, byte) in frame.bytes().iter().enumerate() {
        words[at / 4] |= u32::from(*byte) << (24 - 8 * (at % 4));
    }
    (words, frame.len().div_ceil(4))
}

impl<R: Regs> XcanFd<R> {
    pub const fn new(regs: R, interrupts: u32, rx_depth: u32) -> Self {
        Self {
            regs,
            mode: Mode::Normal,
            fd: false,
            timing: None,
            data_timing: None,
            interrupts,
            rx_depth,
        }
    }

    pub fn regs(&mut self) -> &mut R {
        &mut self.regs
    }

    fn is_stopped(&mut self) -> bool {
        self.regs.read(SRR) & SRR_CEN == 0
    }

    fn apply_timing(&mut self) {
        if let Some(timing) = self.timing {
            self.regs.write(BRPR, u32::from(timing.prescaler) - 1);
            let tseg1 = u32::from(timing.prop) + u32::from(timing.phase1) - 1;
            let btr = (u32::from(timing.sjw) - 1) << 16 | (u32::from(timing.phase2) - 1) << 8 | tseg1;
            self.regs.write(BTR, btr);
        }
        if let Some(timing) = self.data_timing {
            self.regs.write(DP_BRPR, u32::from(timing.prescaler) - 1);
            let tseg1 = u32::from(timing.prop) + u32::from(timing.phase1) - 1;
            let btr = (u32::from(timing.sjw) - 1) << 16 | (u32::from(timing.phase2) - 1) << 8 | tseg1;
            self.regs.write(DP_BTR, btr);
        }
    }

    /// Back to configuration mode with everything cleared, then its timing again, and filter 0 open
    /// to everything, as with no filter on nothing is kept. A filter only takes a new value while it's off.
    fn reset(&mut self) -> Result<(), CanError> {
        self.regs.write(SRR, SRR_SRST);
        if !(0..POLLS).any(|_| self.regs.read(SR) & SR_CONFIG != 0) {
            return Err(CanError::Device);
        }
        self.regs.write(IER, 0);
        self.regs.write(AFR, 0);
        self.regs.write(AFMR, 0);
        self.regs.write(AFIR, 0);
        self.regs.write(AFR, 1);
        self.apply_timing();
        Ok(())
    }

    fn run(&mut self) -> Result<(), CanError> {
        let mode = match self.mode {
            Mode::Normal => 0,
            Mode::Loopback => MSR_LBACK,
            Mode::ListenOnly => MSR_SNOOP,
        };
        self.regs.write(MSR, mode);
        self.regs.write(ICR, u32::MAX);
        self.regs.write(IER, self.interrupts);
        self.regs.write(SRR, SRR_CEN);
        if (0..POLLS).any(|_| self.regs.read(SR) & SR_CONFIG == 0) {
            Ok(())
        } else {
            Err(CanError::Device)
        }
    }
}

impl<R: Regs> CanChip for XcanFd<R> {
    fn timing_min(&self) -> Timing {
        TIMING_MIN
    }

    fn timing_max(&self) -> Timing {
        TIMING_MAX
    }

    fn init(&mut self) -> Result<(), CanError> {
        self.reset()
    }

    fn set_timing(&mut self, timing: &Timing) -> Result<(), CanError> {
        if !self.is_stopped() {
            return Err(CanError::Started);
        }
        if !timing.is_within(&TIMING_MIN, &TIMING_MAX) {
            return Err(CanError::InvalidTiming);
        }
        self.timing = Some(*timing);
        self.apply_timing();
        Ok(())
    }

    fn set_mode(&mut self, mode: Mode) -> Result<(), CanError> {
        if !self.is_stopped() {
            return Err(CanError::Started);
        }
        self.mode = mode;
        Ok(())
    }

    fn start(&mut self) -> Result<(), CanError> {
        if !self.is_stopped() {
            return Err(CanError::Started);
        }
        self.run()
    }

    /// To configuration mode, which takes it off the bus. What's in its FIFO stays there, and what it was
    /// sending is taken back.
    fn stop(&mut self) -> Result<(), CanError> {
        if self.is_stopped() {
            return Err(CanError::Stopped);
        }
        self.regs.write(IER, 0);
        self.regs.write(TCR, 1);
        self.regs.write(SRR, 0);
        // Frames that came before it stopped don't belong to the next time it's started.
        for _ in 0..self.rx_depth {
            if self.receive_raw().is_none() {
                break;
            }
        }
        Ok(())
    }

    fn begin_send(&mut self, frame: &Frame) -> Result<(), CanError> {
        if self.is_stopped() {
            return Err(CanError::Stopped);
        }
        if self.mode == Mode::ListenOnly || (frame.is_fd() && !self.fd) {
            return Err(CanError::Unsupported);
        }
        if len_to_dlc(frame.len()).is_none() {
            return Err(CanError::InvalidFrame);
        }
        let status = self.regs.read(SR);
        if status >> SR_ESTAT_SHIFT & 3 == ESTAT_BUS_OFF {
            return Err(CanError::BusOff);
        }
        if self.regs.read(TRR) & 1 != 0 {
            return Err(CanError::Busy);
        }
        self.regs.write(ICR, INT_TXOK);
        let (id, dlc) = header_words(frame);
        let (words, count) = data_words(frame);
        self.regs.write(TB, id);
        self.regs.write(TB + 4, dlc);
        for (at, word) in words[..count].iter().enumerate() {
            self.regs.write(TB + 8 + at * 4, *word);
        }
        // Asking for buffer 0 to go is what sends it.
        self.regs.write(TRR, 1);
        Ok(())
    }

    /// When its buffer's request is down again: it's gone, as it's only taken back when this says not.
    fn send_finished(&mut self) -> bool {
        self.regs.read(TRR) & 1 == 0
    }

    fn abort_send(&mut self) -> Result<(), CanError> {
        self.regs.write(TCR, 1);
        if (0..POLLS).any(|_| self.regs.read(TRR) & 1 == 0) {
            Ok(())
        } else {
            Err(CanError::Device)
        }
    }

    fn receive(&mut self) -> Result<Option<Frame>, CanError> {
        // Down first, so that one arriving after the FIFO's been seen empty raises it again.
        self.regs.write(ICR, INT_RXOK);
        match self.receive_raw() {
            None => Ok(None),
            Some(result) => result.map(Some),
        }
    }

    fn take_overrun(&mut self) -> bool {
        if self.regs.read(ISR) & INT_RXFOFLW == 0 {
            return false;
        }
        self.regs.write(ICR, INT_RXFOFLW);
        true
    }

    fn acknowledge(&mut self) {
        self.regs.write(ICR, INT_TXOK | INT_BSOFF | INT_ERROR);
    }

    fn state(&mut self) -> (State, ErrorCounts) {
        let errors = self.regs.read(ECR);
        let counts = ErrorCounts {
            tx: errors as u8,
            rx: (errors >> 8) as u8,
        };
        if self.is_stopped() {
            return (State::Stopped, counts);
        }
        let status = self.regs.read(SR);
        let state = match status >> SR_ESTAT_SHIFT & 3 {
            ESTAT_BUS_OFF => State::BusOff,
            ESTAT_ERROR_PASSIVE => State::ErrorPassive,
            ESTAT_ERROR_ACTIVE if status & SR_ERRWRN != 0 => State::ErrorWarning,
            _ => State::ErrorActive,
        };
        (state, counts)
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            fd: true,
            rx_timestamp: true,
            ..Capabilities::CLASSIC
        }
    }

    fn data_timing_min(&self) -> Option<Timing> {
        Some(TIMING_MIN)
    }

    fn data_timing_max(&self) -> Option<Timing> {
        Some(DATA_TIMING_MAX)
    }

    fn set_data_timing(&mut self, timing: &Timing) -> Result<(), CanError> {
        if !self.is_stopped() {
            return Err(CanError::Started);
        }
        if !timing.is_within(&TIMING_MIN, &DATA_TIMING_MAX) {
            return Err(CanError::InvalidTiming);
        }
        self.data_timing = Some(*timing);
        self.apply_timing();
        Ok(())
    }

    /// The controller takes CAN FD frames whatever it's told, so this is only what's sent.
    fn set_fd(&mut self, on: bool) -> Result<(), CanError> {
        if !self.is_stopped() {
            return Err(CanError::Started);
        }
        self.fd = on;
        Ok(())
    }
}

impl<R: Regs> XcanFd<R> {
    /// The frame at the FIFO's read index, if there's one, and then on to the next.
    fn receive_raw(&mut self) -> Option<Result<Frame, CanError>> {
        let status = self.regs.read(FSR);
        if status >> FSR_FL_SHIFT & FSR_FL_MASK == 0 {
            return None;
        }
        let index = (status & FSR_RI_MASK).min(self.rx_depth.saturating_sub(1)) as usize;
        let base = RB + index * BUFFER;
        let id = self.regs.read(base);
        let dlc = self.regs.read(base + 4);
        let length = if dlc & DLC_FDF != 0 {
            dlc_to_len((dlc >> DLC_SHIFT) as u8)
        } else {
            8
        };
        let mut data = [0; 16];
        for (at, word) in data[..length.div_ceil(4)].iter_mut().enumerate() {
            *word = self.regs.read(base + 8 + at * 4);
        }
        // Writing the read index's increment moves it on; the rest of the register can't be written.
        self.regs.write(FSR, FSR_IRI);
        Some(frame_from(id, dlc, &data))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::can::send_waiting;
    use std::vec::Vec;

    const DEPTH: usize = 64;

    /// After PG223. Timing and modes only go in in configuration mode; a reset clears everything, with its
    /// FIFO; a filter only takes a value while it's off, and with none on nothing's kept; the FIFO's
    /// read index moves on by a write of its increment. Frames sent go to `sent`, and in loopback come back.
    struct Chip {
        regs: [u32; 0x2100 / 4 + DEPTH * BUFFER / 4],
        sent: Vec<[u32; 18]>,
        fill: u32,
        read: u32,
        acknowledged: bool,
        resets: u32,
        ignored_writes: u32,
        clock: u16,
    }

    impl Chip {
        fn new() -> Self {
            let mut chip = Self {
                regs: [0; 0x2100 / 4 + DEPTH * BUFFER / 4],
                sent: Vec::new(),
                fill: 0,
                read: 0,
                acknowledged: true,
                resets: 0,
                ignored_writes: 0,
                clock: 100,
            };
            chip.regs[SR / 4] = SR_CONFIG;
            chip
        }

        fn reg(&mut self, offset: usize) -> &mut u32 {
            &mut self.regs[offset / 4]
        }

        fn config(&self) -> bool {
            self.regs[SRR / 4] & SRR_CEN == 0
        }

        /// A frame from the bus, as the controller stores it, if a filter that's on lets it in.
        fn arrive(&mut self, words: [u32; 18]) {
            let open = self.regs[AFR / 4];
            let id = words[0];
            let kept = (0..32).any(|n| {
                open & (1 << n) != 0 && {
                    let mask = self.regs[(AFMR + n * 8) / 4];
                    (id & mask) == (self.regs[(AFIR + n * 8) / 4] & mask)
                }
            });
            if !kept {
                return;
            }
            if self.fill as usize == DEPTH {
                self.regs[ISR / 4] |= INT_RXFOFLW;
                return;
            }
            let slot = (self.read + self.fill) as usize % DEPTH;
            self.clock = self.clock.wrapping_add(7);
            let base = (RB + slot * BUFFER) / 4;
            self.regs[base..base + 18].copy_from_slice(&words);
            self.regs[base + 1] = words[1] & !0xffff | u32::from(self.clock);
            self.fill += 1;
            self.regs[ISR / 4] |= INT_RXOK;
        }
    }

    impl Regs for Chip {
        fn read(&mut self, offset: usize) -> u32 {
            match offset {
                FSR => self.fill << FSR_FL_SHIFT | self.read,
                _ => self.regs[offset / 4],
            }
        }

        fn write(&mut self, offset: usize, value: u32) {
            match offset {
                SRR if value & SRR_SRST != 0 => {
                    *self = Self {
                        sent: core::mem::take(&mut self.sent),
                        acknowledged: self.acknowledged,
                        resets: self.resets + 1,
                        ..Self::new()
                    }
                }
                SRR => {
                    *self.reg(SRR) = value & SRR_CEN;
                    *self.reg(SR) = if value & SRR_CEN != 0 { 0 } else { SR_CONFIG };
                }
                MSR | BRPR | BTR | DP_BRPR | DP_BTR if !self.config() => self.ignored_writes += 1,
                ICR => *self.reg(ISR) &= !value,
                FSR => {
                    if value & FSR_IRI != 0 && self.fill > 0 {
                        self.read = (self.read + 1) % DEPTH as u32;
                        self.fill -= 1;
                    }
                }
                TRR => {
                    *self.reg(TRR) |= value & 1;
                    if self.config() {
                        return;
                    }
                    if self.acknowledged || self.regs[MSR / 4] & MSR_LBACK != 0 {
                        let mut words = [0; 18];
                        words.copy_from_slice(&self.regs[TB / 4..TB / 4 + 18]);
                        *self.reg(TRR) &= !1;
                        *self.reg(ISR) |= INT_TXOK;
                        if self.regs[MSR / 4] & MSR_LBACK != 0 {
                            self.arrive(words);
                        } else {
                            self.sent.push(words);
                        }
                    }
                }
                TCR => *self.reg(TRR) &= !value,
                o if (AFMR..AFMR + 32 * 8).contains(&o) && self.regs[AFR / 4] & (1 << ((o - AFMR) / 8)) != 0 => {
                    self.ignored_writes += 1
                }
                o => *self.reg(o) = value,
            }
        }
    }

    fn started(mode: Mode, fd: bool) -> XcanFd<Chip> {
        let mut can = XcanFd::new(Chip::new(), INT_RXOK, DEPTH as u32);
        can.init().unwrap();
        can.set_mode(mode).unwrap();
        can.set_fd(fd).unwrap();
        can.start().unwrap();
        can
    }

    #[test]
    fn every_kind_of_frame_comes_back_as_it_went_in() {
        let mut can = started(Mode::Loopback, true);
        let bytes: Vec<u8> = (1..=64).collect();
        let mut frames = Vec::new();
        for len in [0, 1, 7, 8, 12, 16, 20, 24, 32, 48, 64] {
            frames.push(Frame::fd(Id::Standard(0x123), &bytes[..len]).unwrap());
            frames.push(
                Frame::fd(Id::Extended(0x1fff_ffff), &bytes[..len])
                    .unwrap()
                    .with_brs()
                    .unwrap(),
            );
        }
        frames.push(Frame::data(Id::Standard(0x7ff), &bytes[..8]).unwrap());
        frames.push(Frame::data(Id::Extended(0x0123_4567), &bytes[..3]).unwrap());
        frames.push(Frame::remote(Id::Standard(0x55), 4).unwrap());
        frames.push(Frame::remote(Id::Extended(0x1555_5555), 8).unwrap());
        for frame in frames {
            send_waiting(&mut can, &frame, 10).unwrap();
            let back = can.receive().unwrap().unwrap();
            assert_eq!(back, frame);
            assert_eq!(
                (back.brs(), back.is_fd(), back.is_remote()),
                (frame.brs(), frame.is_fd(), frame.is_remote())
            );
            assert_eq!(can.receive(), Ok(None));
        }
    }

    #[test]
    fn a_length_goes_as_its_code_and_bytes_from_the_top_of_each_word() {
        let mut can = started(Mode::Normal, true);
        let bytes: Vec<u8> = (1..=20).collect();
        send_waiting(
            &mut can,
            &Frame::fd(Id::Standard(1), &bytes).unwrap().with_brs().unwrap(),
            10,
        )
        .unwrap();
        let sent = can.regs().sent[0];
        assert_eq!(sent[1], 11 << 28 | DLC_FDF | DLC_BRS);
        assert_eq!(
            &sent[2..7],
            &[0x0102_0304, 0x0506_0708, 0x090a_0b0c, 0x0d0e_0f10, 0x1112_1314]
        );
        send_waiting(&mut can, &Frame::data(Id::Standard(1), &[9; 8]).unwrap(), 10).unwrap();
        assert_eq!(can.regs().sent[1][1], 8 << 28);
    }

    #[test]
    fn what_was_received_says_when_and_how() {
        let mut can = started(Mode::Normal, true);
        let mut words = [0u32; 18];
        words[0] = 0x100 << 21;
        words[1] = 15 << 28 | DLC_FDF | DLC_ESI;
        words[2] = 0xaabb_ccdd;
        can.regs().arrive(words);
        let frame = can.receive().unwrap().unwrap();
        assert!(frame.esi() && frame.is_fd() && !frame.brs());
        assert_eq!(frame.len(), 64);
        assert_eq!(&frame.bytes()[..5], &[0xaa, 0xbb, 0xcc, 0xdd, 0]);
        assert_eq!(frame.timestamp(), 107);
        // A classic one's length code past 8 is still 8 bytes.
        words[1] = 12 << 28;
        can.regs().arrive(words);
        assert_eq!(can.receive().unwrap().unwrap().len(), 8);
    }

    #[test]
    fn nothing_is_kept_without_the_open_filter_and_the_fifo_goes_round() {
        let mut can = started(Mode::Normal, false);
        assert_eq!(can.regs().regs[AFR / 4], 1);
        assert_eq!(can.regs().regs[AFMR / 4], 0);
        let mut words = [0u32; 18];
        for round in 0..3 * DEPTH as u32 {
            words[0] = (round & 0x7ff) << 21;
            words[1] = 1 << 28;
            words[2] = round << 24;
            can.regs().arrive(words);
            let frame = can.receive().unwrap().unwrap();
            assert_eq!(frame.id(), Id::Standard((round & 0x7ff) as u16));
            assert_eq!(frame.bytes(), &[round as u8]);
        }
        can.regs().write(AFR, 0);
        can.regs().arrive(words);
        assert_eq!(can.receive(), Ok(None));
    }

    #[test]
    fn a_full_fifo_loses_frames_and_says_so() {
        let mut can = started(Mode::Normal, false);
        let mut words = [0u32; 18];
        words[1] = 0;
        for _ in 0..=DEPTH {
            can.regs().arrive(words);
        }
        assert!(can.take_overrun());
        assert!(!can.take_overrun());
        let mut count = 0;
        while can.receive().unwrap().is_some() {
            count += 1;
        }
        assert_eq!(count, DEPTH);
    }

    #[test]
    fn can_fd_frames_only_go_in_fd_mode() {
        let mut can = started(Mode::Normal, false);
        let frame = Frame::fd(Id::Standard(1), &[1; 12]).unwrap();
        assert_eq!(send_waiting(&mut can, &frame, 10), Err(CanError::Unsupported));
        assert_eq!(can.set_fd(true), Err(CanError::Started));
        can.stop().unwrap();
        can.set_fd(true).unwrap();
        can.start().unwrap();
        send_waiting(&mut can, &frame, 10).unwrap();
        assert!(can.capabilities().fd && can.capabilities().rx_timestamp);
    }

    #[test]
    fn both_phases_timing_goes_in_while_stopped_and_as_the_registers_say() {
        let mut can = XcanFd::new(Chip::new(), 0, DEPTH as u32);
        can.init().unwrap();
        let nominal = Timing {
            sjw: 3,
            prop: 0,
            phase1: 37,
            phase2: 10,
            prescaler: 1,
        };
        let data = Timing {
            sjw: 2,
            prop: 0,
            phase1: 8,
            phase2: 3,
            prescaler: 1,
        };
        can.set_timing(&nominal).unwrap();
        can.set_data_timing(&data).unwrap();
        let chip = can.regs();
        assert_eq!((chip.regs[BRPR / 4], chip.regs[BTR / 4]), (0, 2 << 16 | 9 << 8 | 36));
        assert_eq!(
            (chip.regs[DP_BRPR / 4], chip.regs[DP_BTR / 4]),
            (0, 1 << 16 | 2 << 8 | 7)
        );
        let too_long = Timing { phase1: 33, ..data };
        assert_eq!(can.set_data_timing(&too_long), Err(CanError::InvalidTiming));
        can.start().unwrap();
        assert_eq!(can.set_timing(&nominal), Err(CanError::Started));
        assert_eq!(can.set_data_timing(&data), Err(CanError::Started));
        assert_eq!(can.regs().ignored_writes, 0);
        // A reset keeps them.
        can.stop().unwrap();
        can.init().unwrap();
        assert_eq!(can.regs().regs[DP_BTR / 4], 1 << 16 | 2 << 8 | 7);
    }

    #[test]
    fn a_frame_nobody_takes_is_taken_back_and_the_next_still_goes() {
        let mut can = started(Mode::Normal, false);
        can.regs().acknowledged = false;
        let frame = Frame::data(Id::Standard(1), &[]).unwrap();
        assert_eq!(send_waiting(&mut can, &frame, 10), Err(CanError::Timeout));
        assert_eq!(can.regs().regs[TRR / 4], 0);
        can.regs().acknowledged = true;
        send_waiting(&mut can, &frame, 10).unwrap();
        assert_eq!(can.regs().sent.len(), 1);
    }

    #[test]
    fn it_says_what_is_wrong_from_its_status() {
        let mut can = started(Mode::Normal, false);
        *can.regs().reg(ECR) = 0x8060;
        for (status, state) in [
            (ESTAT_ERROR_ACTIVE << SR_ESTAT_SHIFT, State::ErrorActive),
            (ESTAT_ERROR_ACTIVE << SR_ESTAT_SHIFT | SR_ERRWRN, State::ErrorWarning),
            (ESTAT_ERROR_PASSIVE << SR_ESTAT_SHIFT, State::ErrorPassive),
            (ESTAT_BUS_OFF << SR_ESTAT_SHIFT, State::BusOff),
        ] {
            *can.regs().reg(SR) = status;
            let (seen, counts) = can.state();
            assert_eq!(seen, state);
            assert_eq!(counts, ErrorCounts { tx: 0x60, rx: 0x80 });
        }
        assert_eq!(
            send_waiting(&mut can, &Frame::data(Id::Standard(1), &[]).unwrap(), 10),
            Err(CanError::BusOff)
        );
    }

    #[test]
    fn what_came_while_running_is_gone_after_stopping() {
        let mut can = started(Mode::Normal, false);
        can.regs().arrive([0; 18]);
        can.stop().unwrap();
        assert_eq!(can.state().0, State::Stopped);
        can.start().unwrap();
        assert_eq!(can.receive(), Ok(None));
    }

    #[test]
    fn nonsense_in_its_buffers_is_never_a_panic() {
        let mut rng = crate::testutil::Rng::new(77);
        for _ in 0..20_000 {
            let mut data = [0u32; 16];
            for word in &mut data {
                *word = rng.next() as u32;
            }
            let _ = frame_from(rng.next() as u32, rng.next() as u32, &data);
        }
    }
}
