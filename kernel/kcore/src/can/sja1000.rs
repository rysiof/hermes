//! The NXP SJA1000 in its PeliCAN mode, as on PCI cards and many others, and Zephyr's `can_sja1000`. It
//! has one transmit buffer, a 64-byte receive FIFO, and hardware filters too coarse to be of use, so
//! that it's left accepting everything, and `FilterTable` decides.

use super::{CanChip, CanError, ErrorCounts, Frame, Id, Mode, State, Timing};
use crate::regs::Regs;

const MOD: usize = 0;
const CMR: usize = 1;
const SR: usize = 2;
const IR: usize = 3;
const IER: usize = 4;
const BTR0: usize = 6;
const BTR1: usize = 7;
const OCR: usize = 8;
const RXERR: usize = 14;
const TXERR: usize = 15;
/// The window onto a frame, to transmit or as received, and in reset mode the acceptance filter.
const FRAME: usize = 16;
const ACR0: usize = 16;
const AMR0: usize = 20;
const CDR: usize = 31;

const MOD_RM: u32 = 1 << 0;
const MOD_LOM: u32 = 1 << 1;
const MOD_STM: u32 = 1 << 2;
/// One filter of 32 bits rather than two. It accepts all, so this is only to say something definite.
const MOD_AFM: u32 = 1 << 3;

const CMR_TR: u32 = 1 << 0;
const CMR_AT: u32 = 1 << 1;
const CMR_RRB: u32 = 1 << 2;
const CMR_CDO: u32 = 1 << 3;
/// Self reception request: sent, and received here, needing no acknowledgement in self test mode.
const CMR_SRR: u32 = 1 << 4;

const SR_RBS: u32 = 1 << 0;
const SR_DOS: u32 = 1 << 1;
const SR_TBS: u32 = 1 << 2;
const SR_TCS: u32 = 1 << 3;
const SR_ES: u32 = 1 << 6;
const SR_BS: u32 = 1 << 7;

pub const IR_RI: u32 = 1 << 0;
pub const IR_TI: u32 = 1 << 1;
pub const IR_EI: u32 = 1 << 2;
pub const IR_DOI: u32 = 1 << 3;
pub const IR_EPI: u32 = 1 << 5;
pub const IR_BEI: u32 = 1 << 7;

const CDR_PELICAN: u32 = 1 << 7;
/// Bypassing the input comparator isn't for here; the clock output's off, as nothing's listening to it.
const CDR_CLOCK_OFF: u32 = 1 << 3;
/// Output pins driven in the usual way.
const OCR_NORMAL_PUSH_PULL: u32 = 0xda;

const INFO_EXTENDED: u32 = 1 << 7;
const INFO_REMOTE: u32 = 1 << 6;

/// As the part's datasheet says of an error passive node.
const ERROR_PASSIVE_LIMIT: u8 = 128;

/// In units of one clock of the crystal's half, so that its timings are of the core clock this says.
pub const TIMING_MIN: Timing = Timing {
    sjw: 1,
    prop: 0,
    phase1: 1,
    phase2: 1,
    prescaler: 1,
};
pub const TIMING_MAX: Timing = Timing {
    sjw: 4,
    prop: 0,
    phase1: 16,
    phase2: 8,
    prescaler: 64,
};

/// How long to look at it for a mode change. There's no clock this far down.
const POLLS: u32 = 1_000_000;

/// The chip, over its registers: bytes, in the bottom of each `Regs` word.
pub struct Sja1000<R> {
    regs: R,
    mode: Mode,
    interrupts: u32,
}

impl<R: Regs> Sja1000<R> {
    pub const fn new(regs: R) -> Self {
        Self {
            regs,
            mode: Mode::Normal,
            interrupts: 0,
        }
    }

    /// With these on whenever it's started. Otherwise a driver polls.
    pub const fn with_interrupts(regs: R, interrupts: u32) -> Self {
        Self {
            regs,
            mode: Mode::Normal,
            interrupts,
        }
    }

    pub fn regs(&mut self) -> &mut R {
        &mut self.regs
    }

    fn enter_reset(&mut self) -> Result<(), CanError> {
        let mode = self.regs.read(MOD) | MOD_RM;
        for _ in 0..POLLS {
            self.regs.write(MOD, mode);
            if self.regs.read(MOD) & MOD_RM != 0 {
                return Ok(());
            }
        }
        Err(CanError::Device)
    }

    /// From anything to stopped, in PeliCAN mode, accepting all. It only has a mode that does this after a
    /// hardware reset, in which it's in the other one, whose registers are elsewhere.
    pub fn init(&mut self) -> Result<(), CanError> {
        self.enter_reset()?;
        self.regs.write(CDR, CDR_PELICAN | CDR_CLOCK_OFF);
        if self.regs.read(CDR) & CDR_PELICAN == 0 {
            return Err(CanError::Device);
        }
        self.regs.write(MOD, MOD_RM | MOD_AFM);
        for offset in 0..4 {
            self.regs.write(ACR0 + offset, 0);
            self.regs.write(AMR0 + offset, 0xff);
        }
        self.regs.write(OCR, OCR_NORMAL_PUSH_PULL);
        self.regs.write(IER, 0);
        Ok(())
    }

    pub fn is_stopped(&mut self) -> bool {
        self.regs.read(MOD) & MOD_RM != 0
    }

    pub fn set_timing(&mut self, timing: &Timing) -> Result<(), CanError> {
        if !self.is_stopped() {
            return Err(CanError::Started);
        }
        if !timing.is_within(&TIMING_MIN, &TIMING_MAX) {
            return Err(CanError::InvalidTiming);
        }
        let btr0 = (u32::from(timing.sjw) - 1) << 6 | (u32::from(timing.prescaler) - 1);
        let tseg1 = u32::from(timing.prop) + u32::from(timing.phase1);
        let btr1 = (u32::from(timing.phase2) - 1) << 4 | (tseg1 - 1);
        self.regs.write(BTR0, btr0);
        self.regs.write(BTR1, btr1);
        Ok(())
    }

    pub fn set_mode(&mut self, mode: Mode) -> Result<(), CanError> {
        if !self.is_stopped() {
            return Err(CanError::Started);
        }
        self.mode = mode;
        Ok(())
    }

    /// With these interrupts on, or none, for a driver that polls.
    pub fn start_with(&mut self, interrupts: u32) -> Result<(), CanError> {
        if !self.is_stopped() {
            return Err(CanError::Started);
        }
        let flags = match self.mode {
            Mode::Normal => 0,
            Mode::Loopback => MOD_STM,
            Mode::ListenOnly => MOD_LOM,
        };
        self.regs.write(TXERR, 0);
        self.regs.write(RXERR, 0);
        // Which clears a stale overrun, and anything the interrupt register was holding.
        self.regs.write(CMR, CMR_CDO);
        self.regs.read(IR);
        self.regs.write(MOD, MOD_AFM | flags);
        for _ in 0..POLLS {
            if self.regs.read(MOD) & MOD_RM == 0 {
                self.regs.write(IER, interrupts);
                return Ok(());
            }
            self.regs.write(MOD, MOD_AFM | flags);
        }
        Err(CanError::Device)
    }

    pub fn stop(&mut self) -> Result<(), CanError> {
        self.regs.write(IER, 0);
        if self.is_stopped() {
            return Err(CanError::Stopped);
        }
        self.enter_reset()
    }

    fn write_frame(&mut self, frame: &Frame) {
        let mut info = frame.len() as u32;
        if frame.is_remote() {
            info |= INFO_REMOTE;
        }
        let data_at = match frame.id() {
            Id::Standard(id) => {
                let id = u32::from(id);
                self.regs.write(FRAME, info);
                self.regs.write(FRAME + 1, id >> 3);
                self.regs.write(FRAME + 2, (id & 0x7) << 5);
                FRAME + 3
            }
            Id::Extended(id) => {
                self.regs.write(FRAME, info | INFO_EXTENDED);
                self.regs.write(FRAME + 1, id >> 21);
                self.regs.write(FRAME + 2, (id >> 13) & 0xff);
                self.regs.write(FRAME + 3, (id >> 5) & 0xff);
                self.regs.write(FRAME + 4, (id & 0x1f) << 3);
                FRAME + 5
            }
        };
        for (offset, byte) in frame.bytes().iter().enumerate() {
            self.regs.write(data_at + offset, u32::from(*byte));
        }
    }

    /// Puts a frame in the transmit buffer and asks for it to go, once the last has gone.
    pub fn begin_send(&mut self, frame: &Frame) -> Result<(), CanError> {
        if self.is_stopped() {
            return Err(CanError::Stopped);
        }
        if self.mode == Mode::ListenOnly {
            return Err(CanError::Unsupported);
        }
        let status = self.regs.read(SR);
        if status & SR_BS != 0 {
            return Err(CanError::BusOff);
        }
        if status & SR_TBS == 0 {
            return Err(CanError::Busy);
        }
        self.write_frame(frame);
        let command = if self.mode == Mode::Loopback { CMR_SRR } else { CMR_TR };
        self.regs.write(CMR, command);
        Ok(())
    }

    pub fn send_finished(&mut self) -> bool {
        self.regs.read(SR) & (SR_TCS | SR_TBS) == SR_TCS | SR_TBS
    }

    /// Left there, it'd be sent the next time anybody else appeared.
    pub fn abort_send(&mut self) -> Result<(), CanError> {
        self.regs.write(CMR, CMR_AT);
        if (0..POLLS).any(|_| self.regs.read(SR) & SR_TBS != 0) {
            Ok(())
        } else {
            Err(CanError::Device)
        }
    }

    /// The next frame in its FIFO, gone from there afterwards. One it hasn't got a good way to tell
    /// the length of is the same for ever after, so it's refused: the FIFO's emptied by a restart.
    pub fn receive(&mut self) -> Result<Option<Frame>, CanError> {
        if self.regs.read(SR) & SR_RBS == 0 {
            return Ok(None);
        }
        let info = self.regs.read(FRAME);
        let len = (info & 0x0f).min(8) as u8;
        let (id, data_at) = if info & INFO_EXTENDED != 0 {
            let id = (self.regs.read(FRAME + 1) & 0xff) << 21
                | (self.regs.read(FRAME + 2) & 0xff) << 13
                | (self.regs.read(FRAME + 3) & 0xff) << 5
                | (self.regs.read(FRAME + 4) & 0xff) >> 3;
            (Id::Extended(id), FRAME + 5)
        } else {
            let id = (self.regs.read(FRAME + 1) & 0xff) << 3 | (self.regs.read(FRAME + 2) & 0xff) >> 5;
            (Id::Standard(id as u16), FRAME + 3)
        };
        let frame = if info & INFO_REMOTE != 0 {
            Frame::remote(id, len)
        } else {
            let mut data = [0; 8];
            for (offset, byte) in data[..usize::from(len)].iter_mut().enumerate() {
                *byte = self.regs.read(data_at + offset) as u8;
            }
            Frame::data(id, &data[..usize::from(len)])
        };
        self.regs.write(CMR, CMR_RRB);
        frame.map(Some).map_err(|_| CanError::Device)
    }

    /// Reading it clears all but what's still waiting in the FIFO.
    pub fn take_interrupts(&mut self) -> u32 {
        self.regs.read(IR)
    }

    /// Whether frames have been lost since last asked, and forgets it.
    pub fn take_overrun(&mut self) -> bool {
        if self.regs.read(SR) & SR_DOS == 0 {
            return false;
        }
        self.regs.write(CMR, CMR_CDO);
        true
    }

    pub fn state(&mut self) -> (State, ErrorCounts) {
        let counts = ErrorCounts {
            tx: self.regs.read(TXERR) as u8,
            rx: self.regs.read(RXERR) as u8,
        };
        if self.is_stopped() {
            return (State::Stopped, counts);
        }
        let status = self.regs.read(SR);
        let state = if status & SR_BS != 0 {
            State::BusOff
        } else if counts.tx >= ERROR_PASSIVE_LIMIT || counts.rx >= ERROR_PASSIVE_LIMIT {
            State::ErrorPassive
        } else if status & SR_ES != 0 {
            State::ErrorWarning
        } else {
            State::ErrorActive
        };
        (state, counts)
    }
}

impl<R: Regs> CanChip for Sja1000<R> {
    fn timing_min(&self) -> Timing {
        TIMING_MIN
    }

    fn timing_max(&self) -> Timing {
        TIMING_MAX
    }

    fn init(&mut self) -> Result<(), CanError> {
        Sja1000::init(self)
    }

    fn set_timing(&mut self, timing: &Timing) -> Result<(), CanError> {
        Sja1000::set_timing(self, timing)
    }

    fn set_mode(&mut self, mode: Mode) -> Result<(), CanError> {
        Sja1000::set_mode(self, mode)
    }

    fn start(&mut self) -> Result<(), CanError> {
        self.start_with(self.interrupts)
    }

    fn stop(&mut self) -> Result<(), CanError> {
        Sja1000::stop(self)
    }

    fn begin_send(&mut self, frame: &Frame) -> Result<(), CanError> {
        Sja1000::begin_send(self, frame)
    }

    fn send_finished(&mut self) -> bool {
        Sja1000::send_finished(self)
    }

    fn abort_send(&mut self) -> Result<(), CanError> {
        Sja1000::abort_send(self)
    }

    fn receive(&mut self) -> Result<Option<Frame>, CanError> {
        Sja1000::receive(self)
    }

    fn acknowledge(&mut self) {
        self.take_interrupts();
    }

    fn take_overrun(&mut self) -> bool {
        Sja1000::take_overrun(self)
    }

    fn state(&mut self) -> (State, ErrorCounts) {
        Sja1000::state(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::can::send_waiting;

    /// A chip from its datasheet, which is pickier than QEMU's model: timing and filters only go in
    /// in reset mode, and there's a transmit buffer that a frame sits in until there's someone to ack it.
    struct Chip {
        mode: u32,
        clock_divider: u32,
        btr: [u32; 2],
        acceptance: [u32; 8],
        ier: u32,
        interrupts: u32,
        tx_buffer: [u32; 13],
        tx_pending: bool,
        sent: [Option<[u32; 13]>; 4],
        sent_count: usize,
        commands: [u32; 8],
        command_count: usize,
        acknowledged: bool,
        fifo: [u8; 64],
        fifo_len: usize,
        fifo_head: usize,
        overrun: bool,
        tx_errors: u32,
        rx_errors: u32,
        bus_off: bool,
        ignored_writes: u32,
    }

    impl Chip {
        fn new() -> Self {
            Self {
                mode: MOD_RM,
                clock_divider: 0,
                btr: [0; 2],
                acceptance: [0; 8],
                ier: 0,
                interrupts: 0,
                tx_buffer: [0; 13],
                tx_pending: false,
                sent: [None; 4],
                sent_count: 0,
                commands: [0; 8],
                command_count: 0,
                acknowledged: true,
                fifo: [0; 64],
                fifo_len: 0,
                fifo_head: 0,
                overrun: false,
                tx_errors: 0,
                rx_errors: 0,
                bus_off: false,
                ignored_writes: 0,
            }
        }

        fn in_reset(&self) -> bool {
            self.mode & MOD_RM != 0
        }

        /// One frame arriving in the FIFO, as its bytes.
        fn arrive(&mut self, bytes: &[u8]) {
            if self.in_reset() {
                return;
            }
            if self.fifo_len + bytes.len() > self.fifo.len() {
                self.overrun = true;
                self.interrupts |= IR_DOI;
                return;
            }
            for byte in bytes {
                self.fifo[(self.fifo_head + self.fifo_len) % 64] = *byte;
                self.fifo_len += 1;
            }
            self.interrupts |= IR_RI;
        }

        fn current_frame_length(&self) -> usize {
            let info = u32::from(self.fifo[self.fifo_head]);
            let header = if info & INFO_EXTENDED != 0 { 5 } else { 3 };
            header
                + if info & INFO_REMOTE != 0 {
                    0
                } else {
                    (info & 0xf) as usize
                }
        }

        fn transmit(&mut self, command: u32) {
            self.tx_pending = true;
            if self.acknowledged || command & CMR_SRR != 0 || self.mode & MOD_STM != 0 {
                self.tx_pending = false;
                self.sent[self.sent_count] = Some(self.tx_buffer);
                self.sent_count += 1;
                self.interrupts |= IR_TI;
                if command & CMR_SRR != 0 {
                    let bytes: [u8; 13] = core::array::from_fn(|index| self.tx_buffer[index] as u8);
                    let info = self.tx_buffer[0];
                    let length = if info & INFO_EXTENDED != 0 { 5 } else { 3 } + (info & 0xf) as usize;
                    self.arrive(&bytes[..length]);
                }
            }
        }
    }

    impl Regs for Chip {
        fn read(&mut self, offset: usize) -> u32 {
            match offset {
                MOD => self.mode,
                SR => {
                    let mut status = 0;
                    if self.fifo_len > 0 {
                        status |= SR_RBS;
                    }
                    if self.overrun {
                        status |= SR_DOS;
                    }
                    if !self.tx_pending {
                        status |= SR_TBS | SR_TCS;
                    }
                    if self.bus_off {
                        status |= SR_BS | SR_ES;
                    }
                    status
                }
                IR => {
                    let value = self.interrupts;
                    self.interrupts = if self.fifo_len > 0 { IR_RI } else { 0 };
                    value
                }
                IER => self.ier,
                BTR0 => self.btr[0],
                BTR1 => self.btr[1],
                RXERR => self.rx_errors,
                TXERR => self.tx_errors,
                CDR => self.clock_divider,
                16..=28 if self.in_reset() => self.acceptance.get(offset - 16).copied().unwrap_or(0),
                16..=28 => u32::from(self.fifo[(self.fifo_head + offset - 16) % 64]),
                _ => 0,
            }
        }

        fn write(&mut self, offset: usize, value: u32) {
            match offset {
                MOD => self.mode = value & 0xf,
                CMR => {
                    self.commands[self.command_count % 8] = value;
                    self.command_count += 1;
                    if value & CMR_AT != 0 {
                        self.tx_pending = false;
                    }
                    if value & (CMR_TR | CMR_SRR) != 0 {
                        self.transmit(value);
                    }
                    if value & CMR_RRB != 0 && self.fifo_len > 0 {
                        let length = self.current_frame_length();
                        self.fifo_head = (self.fifo_head + length) % 64;
                        self.fifo_len -= length;
                    }
                    if value & CMR_CDO != 0 {
                        self.overrun = false;
                    }
                }
                IER => self.ier = value,
                BTR0 | BTR1 if !self.in_reset() => self.ignored_writes += 1,
                BTR0 => self.btr[0] = value,
                BTR1 => self.btr[1] = value,
                CDR if !self.in_reset() => self.ignored_writes += 1,
                CDR => self.clock_divider = value,
                OCR if !self.in_reset() => self.ignored_writes += 1,
                RXERR | TXERR if !self.in_reset() => self.ignored_writes += 1,
                RXERR => self.rx_errors = value,
                TXERR => self.tx_errors = value,
                16..=23 if self.in_reset() => self.acceptance[offset - 16] = value,
                16..=28 if !self.in_reset() => self.tx_buffer[offset - 16] = value,
                _ => {}
            }
        }
    }

    fn started() -> Sja1000<Chip> {
        let mut can = Sja1000::new(Chip::new());
        can.init().unwrap();
        can.start_with(IR_RI | IR_DOI).unwrap();
        can
    }

    #[test]
    fn it_ends_up_in_pelican_mode_accepting_everything_in_a_definite_state() {
        let mut can = Sja1000::new(Chip::new());
        can.init().unwrap();
        let chip = can.regs();
        assert_ne!(chip.clock_divider & CDR_PELICAN, 0);
        assert_eq!(&chip.acceptance[4..8], &[0xff; 4]);
        assert_eq!(chip.mode & MOD_RM, MOD_RM);
        assert_eq!(chip.ier, 0);
    }

    #[test]
    fn a_chip_that_does_not_stick_in_pelican_mode_is_not_taken_for_one() {
        struct Stuck;
        impl Regs for Stuck {
            fn read(&mut self, offset: usize) -> u32 {
                if offset == MOD { MOD_RM } else { 0 }
            }
            fn write(&mut self, _: usize, _: u32) {}
        }
        assert_eq!(Sja1000::new(Stuck).init(), Err(CanError::Device));
    }

    #[test]
    fn timing_goes_in_as_its_registers_say() {
        let mut can = Sja1000::new(Chip::new());
        can.init().unwrap();
        let timing = Timing {
            sjw: 2,
            prop: 0,
            phase1: 13,
            phase2: 2,
            prescaler: 4,
        };
        can.set_timing(&timing).unwrap();
        assert_eq!(can.regs().btr, [1 << 6 | 3, 1 << 4 | 12]);
    }

    #[test]
    fn timing_it_cannot_do_is_refused_and_so_is_any_while_running() {
        let mut can = Sja1000::new(Chip::new());
        can.init().unwrap();
        let bad = Timing {
            sjw: 1,
            prop: 0,
            phase1: 17,
            phase2: 2,
            prescaler: 1,
        };
        assert_eq!(can.set_timing(&bad), Err(CanError::InvalidTiming));
        can.start_with(0).unwrap();
        let good = Timing {
            sjw: 1,
            prop: 0,
            phase1: 13,
            phase2: 2,
            prescaler: 4,
        };
        assert_eq!(can.set_timing(&good), Err(CanError::Started));
        assert_eq!(can.set_mode(Mode::Loopback), Err(CanError::Started));
        assert_eq!(can.start_with(0), Err(CanError::Started));
        assert_eq!(can.regs().ignored_writes, 0);
    }

    #[test]
    fn stopping_twice_says_so_and_a_stopped_one_sends_nothing() {
        let mut can = started();
        can.stop().unwrap();
        assert_eq!(can.stop(), Err(CanError::Stopped));
        let frame = Frame::data(Id::Standard(1), &[]).unwrap();
        assert_eq!(send_waiting(&mut can, &frame, 10), Err(CanError::Stopped));
        assert_eq!(can.regs().sent_count, 0);
    }

    #[test]
    fn stopping_turns_its_interrupts_off() {
        let mut can = started();
        assert_ne!(can.regs().ier, 0);
        can.stop().unwrap();
        assert_eq!(can.regs().ier, 0);
    }

    #[test]
    fn a_standard_frame_is_laid_out_as_the_part_wants_it() {
        let mut can = started();
        send_waiting(&mut can, &Frame::data(Id::Standard(0x5a5), &[1, 2, 3]).unwrap(), 10).unwrap();
        let sent = can.regs().sent[0].unwrap();
        assert_eq!(&sent[..6], &[3, 0x5a5 >> 3, 0x5 << 5, 1, 2, 3]);
    }

    #[test]
    fn an_extended_frame_is_too() {
        let mut can = started();
        send_waiting(&mut can, &Frame::data(Id::Extended(0x1234_5678), &[9]).unwrap(), 10).unwrap();
        let sent = can.regs().sent[0].unwrap();
        assert_eq!(
            &sent[..6],
            &[
                1 | INFO_EXTENDED,
                0x1234_5678 >> 21,
                (0x1234_5678 >> 13) & 0xff,
                (0x1234_5678 >> 5) & 0xff,
                (0x18) << 3,
                9
            ]
        );
    }

    #[test]
    fn a_remote_frame_that_asks_for_something_has_no_data_after_it_in_the_fifo() {
        let mut can = started();
        // QEMU's keeps as many bytes after it as it asks for, and releases it without them, so that the
        // next is read from the wrong place, and only this model says that this is right.
        can.regs().arrive(&[4 | 0x40, 0x10, 0]);
        can.regs().arrive(&[1, 0, 0x20, 42]);
        let remote = can.receive().unwrap().unwrap();
        assert_eq!((remote.is_remote(), remote.len()), (true, 4));
        assert_eq!(can.receive().unwrap().unwrap().bytes(), &[42]);
    }

    #[test]
    fn a_remote_frame_says_so_and_how_much_it_wants() {
        let mut can = started();
        send_waiting(&mut can, &Frame::remote(Id::Standard(0x10), 5).unwrap(), 10).unwrap();
        assert_eq!(can.regs().sent[0].unwrap()[0], 5 | INFO_REMOTE);
    }

    #[test]
    fn frames_come_back_as_they_went_in_either_format() {
        let mut can = Sja1000::new(Chip::new());
        can.init().unwrap();
        can.set_mode(Mode::Loopback).unwrap();
        can.start_with(IR_RI).unwrap();
        for frame in [
            Frame::data(Id::Standard(0x7ff), &[]).unwrap(),
            Frame::data(Id::Standard(0), &[1, 2, 3, 4, 5, 6, 7, 8]).unwrap(),
            Frame::data(Id::Extended(0x1fff_ffff), &[0xff; 8]).unwrap(),
            Frame::data(Id::Extended(0), &[0]).unwrap(),
        ] {
            send_waiting(&mut can, &frame, 10).unwrap();
            assert_eq!(can.receive(), Ok(Some(frame)));
            assert_eq!(can.receive(), Ok(None));
        }
    }

    #[test]
    fn loopback_asks_for_self_reception_and_normal_does_not() {
        let mut can = Sja1000::new(Chip::new());
        can.init().unwrap();
        can.set_mode(Mode::Loopback).unwrap();
        can.start_with(0).unwrap();
        assert_ne!(can.regs().mode & MOD_STM, 0);
        send_waiting(&mut can, &Frame::data(Id::Standard(1), &[]).unwrap(), 10).unwrap();
        let chip = can.regs();
        assert_eq!(chip.commands[chip.command_count - 1], CMR_SRR);

        let mut can = started();
        assert_eq!(can.regs().mode & (MOD_STM | MOD_LOM), 0);
        send_waiting(&mut can, &Frame::data(Id::Standard(1), &[]).unwrap(), 10).unwrap();
        let chip = can.regs();
        assert_eq!(chip.commands[chip.command_count - 1], CMR_TR);
    }

    #[test]
    fn listening_only_hears_and_refuses_to_send() {
        let mut can = Sja1000::new(Chip::new());
        can.init().unwrap();
        can.set_mode(Mode::ListenOnly).unwrap();
        can.start_with(0).unwrap();
        assert_ne!(can.regs().mode & MOD_LOM, 0);
        assert_eq!(
            send_waiting(&mut can, &Frame::data(Id::Standard(1), &[]).unwrap(), 10),
            Err(CanError::Unsupported)
        );
        can.regs().arrive(&[1, 0, 0x20, 42]);
        let frame = can.receive().unwrap().unwrap();
        assert_eq!((frame.id(), frame.bytes()), (Id::Standard(1), &[42u8][..]));
    }

    #[test]
    fn a_frame_nobody_acknowledges_is_taken_back_and_not_left_to_go_later() {
        let mut can = started();
        can.regs().acknowledged = false;
        assert_eq!(
            send_waiting(&mut can, &Frame::data(Id::Standard(1), &[]).unwrap(), 10),
            Err(CanError::Timeout)
        );
        let chip = can.regs();
        assert_eq!(chip.commands[chip.command_count - 1], CMR_AT);
        assert!(!chip.tx_pending);
        // And the next can go.
        chip.acknowledged = true;
        send_waiting(&mut can, &Frame::data(Id::Standard(2), &[]).unwrap(), 10).unwrap();
        assert_eq!(can.regs().sent_count, 1);
    }

    #[test]
    fn bus_off_is_a_reason_not_to_send_and_is_reported() {
        let mut can = started();
        can.regs().bus_off = true;
        assert_eq!(
            send_waiting(&mut can, &Frame::data(Id::Standard(1), &[]).unwrap(), 10),
            Err(CanError::BusOff)
        );
        assert_eq!(can.state().0, State::BusOff);
    }

    #[test]
    fn states_come_from_the_counters_and_status_in_order() {
        let mut can = Sja1000::new(Chip::new());
        can.init().unwrap();
        assert_eq!(can.state().0, State::Stopped);
        can.start_with(0).unwrap();
        assert_eq!(can.state().0, State::ErrorActive);
        can.regs().tx_errors = 128;
        let (state, counts) = can.state();
        assert_eq!((state, counts.tx), (State::ErrorPassive, 128));
        can.regs().tx_errors = 0;
        can.regs().rx_errors = 128;
        assert_eq!(can.state().0, State::ErrorPassive);
    }

    #[test]
    fn starting_clears_the_counts() {
        let mut can = started();
        can.stop().unwrap();
        can.regs().tx_errors = 99;
        can.start_with(0).unwrap();
        assert_eq!(can.state().1.tx, 0);
    }

    #[test]
    fn each_frame_is_released_after_being_read_and_the_next_is_then_there() {
        let mut can = started();
        can.regs().arrive(&[1, 0, 0x20, 42]);
        can.regs().arrive(&[0, 0, 0x40]);
        assert_eq!(can.receive().unwrap().unwrap().id(), Id::Standard(1));
        assert_eq!(can.receive().unwrap().unwrap().id(), Id::Standard(2));
        assert_eq!(can.receive(), Ok(None));
        assert_eq!(can.regs().fifo_len, 0);
    }

    #[test]
    fn frames_going_round_the_end_of_the_fifo_come_out_whole() {
        let mut can = started();
        for round in 0..100u8 {
            can.regs().arrive(&[3, 0, 0x20, round, round, round]);
            let frame = can.receive().unwrap().unwrap();
            assert_eq!(frame.bytes(), &[round; 3]);
        }
    }

    #[test]
    fn a_full_fifo_is_found_out_and_forgotten_once_told() {
        let mut can = started();
        for _ in 0..7 {
            can.regs().arrive(&[8, 0, 0x20, 0, 0, 0, 0, 0, 0, 0, 0]);
        }
        assert!(can.take_overrun());
        assert!(!can.take_overrun());
        // What did fit isn't lost.
        for _ in 0..5 {
            assert!(can.receive().unwrap().is_some());
        }
    }

    #[test]
    fn an_impossible_length_is_read_as_8_as_the_part_treats_one() {
        let mut can = started();
        can.regs()
            .arrive(&[15, 0, 0x20, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15]);
        assert_eq!(can.receive().unwrap().unwrap().bytes(), &[1, 2, 3, 4, 5, 6, 7, 8]);
    }
}
