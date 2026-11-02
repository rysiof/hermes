//! Xilinx's CAN controller, as on the Zynq and ZynqMP, with four-word frames in FIFOs.
//!
//! Hardware filters aren't used, and all frames come in for `FilterTable` to decide about. Frames are
//! laid out as the manual says, with the first data byte in the top of a word. QEMU's model doesn't
//! look inside a frame, so that only shows as the bytes coming back in the right order.

use super::{CanChip, CanError, ErrorCounts, Frame, Id, Mode, State, Timing};
use crate::regs::Regs;

const SRR: usize = 0x00;
const MSR: usize = 0x04;
const BRPR: usize = 0x08;
const BTR: usize = 0x0c;
const ECR: usize = 0x10;
const SR: usize = 0x18;
const ISR: usize = 0x1c;
const IER: usize = 0x20;
const ICR: usize = 0x24;
const TX_ID: usize = 0x30;
const TX_DLC: usize = 0x34;
const TX_DATA1: usize = 0x38;
const TX_DATA2: usize = 0x3c;
const RX_ID: usize = 0x50;
const RX_DLC: usize = 0x54;
const RX_DATA1: usize = 0x58;
const RX_DATA2: usize = 0x5c;
const AFR: usize = 0x60;

const SRR_SRST: u32 = 1 << 0;
const SRR_CEN: u32 = 1 << 1;
const MSR_LBACK: u32 = 1 << 1;
const MSR_SNOOP: u32 = 1 << 2;

const SR_CONFIG: u32 = 1 << 0;
const SR_ERRWRN: u32 = 1 << 6;
const SR_ESTAT_SHIFT: u32 = 7;
const SR_TXFLL: u32 = 1 << 10;
const ESTAT_ERROR_ACTIVE: u32 = 1;
const ESTAT_BUS_OFF: u32 = 2;
const ESTAT_ERROR_PASSIVE: u32 = 3;

const INT_TXOK: u32 = 1 << 1;
const INT_RXOK: u32 = 1 << 4;
const INT_RXOFLW: u32 = 1 << 6;
pub const INT_RXNEMP: u32 = 1 << 7;
pub const INT_BSOFF: u32 = 1 << 9;

const ID_STANDARD_SHIFT: u32 = 21;
const ID_SRR: u32 = 1 << 20;
const ID_IDE: u32 = 1 << 19;
const ID_LOW_SHIFT: u32 = 1;
const ID_LOW_MASK: u32 = 0x3_ffff;
const ID_RTR: u32 = 1 << 0;
const DLC_SHIFT: u32 = 28;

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
    prescaler: 256,
};

const POLLS: u32 = 1_000_000;

pub struct Xcan<R> {
    regs: R,
    mode: Mode,
    timing: Option<Timing>,
    interrupts: u32,
}

/// The ID word of a frame, as the controller has it.
pub fn id_word(frame: &Frame) -> u32 {
    let remote = frame.is_remote();
    match frame.id() {
        Id::Standard(id) => u32::from(id) << ID_STANDARD_SHIFT | if remote { ID_SRR } else { 0 },
        // The top 11 bits, then the low 18, with the two flag bits always set between them.
        Id::Extended(id) => {
            (id >> 18) << ID_STANDARD_SHIFT
                | ID_SRR
                | ID_IDE
                | (id & ID_LOW_MASK) << ID_LOW_SHIFT
                | if remote { ID_RTR } else { 0 }
        }
    }
}

fn frame_from(id: u32, dlc: u32, first: u32, second: u32) -> Result<Frame, CanError> {
    let len = (dlc >> DLC_SHIFT).min(8) as u8;
    let (identifier, remote) = if id & ID_IDE != 0 {
        let raw = (id >> ID_STANDARD_SHIFT) << 18 | (id >> ID_LOW_SHIFT) & ID_LOW_MASK;
        (Id::Extended(raw), id & ID_RTR != 0)
    } else {
        (Id::Standard((id >> ID_STANDARD_SHIFT) as u16), id & ID_SRR != 0)
    };
    let frame = if remote {
        Frame::remote(identifier, len)
    } else {
        let [b0, b1, b2, b3] = first.to_be_bytes();
        let [b4, b5, b6, b7] = second.to_be_bytes();
        Frame::data(identifier, &[b0, b1, b2, b3, b4, b5, b6, b7][..usize::from(len)])
    };
    frame.map_err(|_| CanError::Device)
}

impl<R: Regs> Xcan<R> {
    pub const fn new(regs: R, interrupts: u32) -> Self {
        Self {
            regs,
            mode: Mode::Normal,
            timing: None,
            interrupts,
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
            let btr = (u32::from(timing.sjw) - 1) << 7 | (u32::from(timing.phase2) - 1) << 4 | tseg1;
            self.regs.write(BTR, btr);
        }
    }

    /// Back to where it was before it was ever started. A reset also clears its timing and mode, and
    /// it's the only way to take back a frame in its FIFO.
    fn reset(&mut self) -> Result<(), CanError> {
        self.regs.write(SRR, SRR_SRST);
        if !(0..POLLS).any(|_| self.regs.read(SR) & SR_CONFIG != 0) {
            return Err(CanError::Device);
        }
        self.regs.write(AFR, 0);
        self.regs.write(IER, 0);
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

impl<R: Regs> CanChip for Xcan<R> {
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

    fn stop(&mut self) -> Result<(), CanError> {
        if self.is_stopped() {
            return Err(CanError::Stopped);
        }
        self.regs.write(IER, 0);
        self.regs.write(SRR, 0);
        Ok(())
    }

    fn begin_send(&mut self, frame: &Frame) -> Result<(), CanError> {
        if self.is_stopped() {
            return Err(CanError::Stopped);
        }
        if self.mode == Mode::ListenOnly {
            return Err(CanError::Unsupported);
        }
        let status = self.regs.read(SR);
        if status >> SR_ESTAT_SHIFT & 3 == ESTAT_BUS_OFF {
            return Err(CanError::BusOff);
        }
        if status & SR_TXFLL != 0 {
            return Err(CanError::Busy);
        }
        self.regs.write(ICR, INT_TXOK);
        let mut bytes = [0; 8];
        bytes[..frame.bytes().len()].copy_from_slice(frame.bytes());
        self.regs.write(TX_ID, id_word(frame));
        self.regs.write(TX_DLC, (frame.len() as u32) << DLC_SHIFT);
        self.regs
            .write(TX_DATA1, u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]));
        // Writing this one is what sends it.
        self.regs
            .write(TX_DATA2, u32::from_be_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]));
        Ok(())
    }

    fn send_finished(&mut self) -> bool {
        if self.regs.read(ISR) & INT_TXOK == 0 {
            return false;
        }
        self.regs.write(ICR, INT_TXOK);
        true
    }

    /// By the only way there is: a reset, and starting again as it was. That's frames received and
    /// not yet taken lost too.
    fn abort_send(&mut self) -> Result<(), CanError> {
        self.reset()?;
        self.run()
    }

    fn receive(&mut self) -> Result<Option<Frame>, CanError> {
        if self.regs.read(ISR) & INT_RXNEMP == 0 {
            return Ok(None);
        }
        // Reading all four in this order, as whichever one makes it go on to the next differs between
        // the two parts. Which also leaves its flag up, if there's another.
        let id = self.regs.read(RX_ID);
        let dlc = self.regs.read(RX_DLC);
        let first = self.regs.read(RX_DATA1);
        let second = self.regs.read(RX_DATA2);
        self.regs.write(ICR, INT_RXNEMP | INT_RXOK);
        frame_from(id, dlc, first, second).map(Some)
    }

    fn take_overrun(&mut self) -> bool {
        if self.regs.read(ISR) & INT_RXOFLW == 0 {
            return false;
        }
        self.regs.write(ICR, INT_RXOFLW);
        true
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::can::send_waiting;

    /// From the manual. Timing's only written in configuration mode; a reset clears everything,
    /// including its FIFO, and a frame goes unless nobody's there to acknowledge it.
    struct Chip {
        srr: u32,
        msr: u32,
        brpr: u32,
        btr: u32,
        isr: u32,
        ier: u32,
        tx: [u32; 4],
        sent: [u32; 4],
        sent_count: u32,
        acknowledged: bool,
        rx: [[u32; 4]; 4],
        rx_count: usize,
        resets: u32,
        status: u32,
        ignored_writes: u32,
    }

    impl Chip {
        fn new() -> Self {
            Self {
                srr: 0,
                msr: 0,
                brpr: 0,
                btr: 0,
                isr: 0,
                ier: 0,
                tx: [0; 4],
                sent: [0; 4],
                sent_count: 0,
                acknowledged: true,
                rx: [[0; 4]; 4],
                rx_count: 0,
                resets: 0,
                status: 0,
                ignored_writes: 0,
            }
        }

        fn config(&self) -> bool {
            self.srr & SRR_CEN == 0
        }

        fn push_rx(&mut self, words: [u32; 4]) {
            self.rx[self.rx_count] = words;
            self.rx_count += 1;
            self.isr |= INT_RXOK | INT_RXNEMP;
        }
    }

    impl Regs for Chip {
        fn read(&mut self, offset: usize) -> u32 {
            match offset {
                SRR => self.srr,
                MSR => self.msr,
                BRPR => self.brpr,
                BTR => self.btr,
                SR => self.status | (u32::from(self.config()) * SR_CONFIG),
                ISR => self.isr | if self.rx_count > 0 { INT_RXNEMP } else { 0 },
                IER => self.ier,
                RX_ID | RX_DLC | RX_DATA1 => self.rx[0][(offset - RX_ID) / 4],
                RX_DATA2 => {
                    let last = self.rx[0][3];
                    self.rx.copy_within(1.., 0);
                    self.rx_count -= 1;
                    last
                }
                _ => 0,
            }
        }

        fn write(&mut self, offset: usize, value: u32) {
            match offset {
                SRR if value & SRR_SRST != 0 => {
                    *self = Self {
                        acknowledged: self.acknowledged,
                        resets: self.resets + 1,
                        sent: self.sent,
                        sent_count: self.sent_count,
                        ..Self::new()
                    }
                }
                SRR => self.srr = value,
                MSR | BRPR | BTR if !self.config() => self.ignored_writes += 1,
                MSR => self.msr = value,
                BRPR => self.brpr = value,
                BTR => self.btr = value,
                IER => self.ier = value,
                ICR => self.isr &= !value,
                TX_ID | TX_DLC | TX_DATA1 => self.tx[(offset - TX_ID) / 4] = value,
                TX_DATA2 => {
                    self.tx[3] = value;
                    if self.acknowledged || self.msr & MSR_LBACK != 0 {
                        self.sent = self.tx;
                        self.sent_count += 1;
                        self.isr |= INT_TXOK;
                        if self.msr & MSR_LBACK != 0 {
                            let words = self.tx;
                            self.push_rx(words);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    fn started(mode: Mode) -> Xcan<Chip> {
        let mut can = Xcan::new(Chip::new(), INT_RXNEMP);
        can.init().unwrap();
        can.set_mode(mode).unwrap();
        can.start().unwrap();
        can
    }

    #[test]
    fn identifiers_are_split_as_the_manual_says() {
        let standard = Frame::data(Id::Standard(0x5a5), &[]).unwrap();
        assert_eq!(id_word(&standard), 0x5a5 << 21);
        let remote = Frame::remote(Id::Standard(0x5a5), 1).unwrap();
        assert_eq!(id_word(&remote), 0x5a5 << 21 | ID_SRR);
        let extended = Frame::data(Id::Extended(0x1234_5678), &[]).unwrap();
        assert_eq!(
            id_word(&extended),
            (0x1234_5678 >> 18) << 21 | ID_SRR | ID_IDE | (0x1234_5678 & 0x3_ffff) << 1
        );
        assert_ne!(id_word(&Frame::remote(Id::Extended(1), 0).unwrap()) & ID_RTR, 0);
    }

    #[test]
    fn frames_come_back_as_they_went_in() {
        let mut can = started(Mode::Loopback);
        for frame in [
            Frame::data(Id::Standard(0x7ff), &[]).unwrap(),
            Frame::data(Id::Standard(1), &[1, 2, 3, 4, 5, 6, 7, 8]).unwrap(),
            Frame::data(Id::Extended(0x1fff_ffff), &[0xaa, 0x55]).unwrap(),
            Frame::remote(Id::Extended(0x1234_5678), 3).unwrap(),
            Frame::remote(Id::Standard(0x123), 8).unwrap(),
        ] {
            send_waiting(&mut can, &frame, 10).unwrap();
            assert_eq!(can.receive(), Ok(Some(frame)));
            assert_eq!(can.receive(), Ok(None));
        }
    }

    #[test]
    fn the_first_data_byte_is_at_the_top_of_its_word() {
        let mut can = started(Mode::Normal);
        send_waiting(&mut can, &Frame::data(Id::Standard(1), &[1, 2, 3, 4, 5]).unwrap(), 10).unwrap();
        let sent = can.regs().sent;
        assert_eq!(sent[1], 5 << 28);
        assert_eq!((sent[2], sent[3]), (0x0102_0304, 0x0500_0000));
    }

    #[test]
    fn timing_only_goes_in_while_stopped_and_as_the_registers_say() {
        let mut can = Xcan::new(Chip::new(), 0);
        can.init().unwrap();
        let timing = Timing {
            sjw: 2,
            prop: 0,
            phase1: 13,
            phase2: 2,
            prescaler: 3,
        };
        can.set_timing(&timing).unwrap();
        assert_eq!((can.regs().brpr, can.regs().btr), (2, 1 << 7 | 1 << 4 | 12));
        can.start().unwrap();
        assert_eq!(can.set_timing(&timing), Err(CanError::Started));
        assert_eq!(can.set_mode(Mode::Normal), Err(CanError::Started));
        assert_eq!(can.regs().ignored_writes, 0);
    }

    #[test]
    fn a_frame_that_will_not_go_is_taken_back_by_a_reset_that_keeps_everything_else() {
        let mut can = Xcan::new(Chip::new(), INT_RXNEMP);
        can.init().unwrap();
        let timing = Timing {
            sjw: 2,
            prop: 0,
            phase1: 13,
            phase2: 2,
            prescaler: 3,
        };
        can.set_timing(&timing).unwrap();
        can.start().unwrap();
        can.regs().acknowledged = false;
        let resets = can.regs().resets;
        assert_eq!(
            send_waiting(&mut can, &Frame::data(Id::Standard(1), &[]).unwrap(), 10),
            Err(CanError::Timeout)
        );
        let chip = can.regs();
        assert_eq!(chip.resets, resets + 1);
        assert_eq!(chip.brpr, 2);
        assert_eq!(chip.ier, INT_RXNEMP);
        assert_eq!(chip.srr, SRR_CEN);
        chip.acknowledged = true;
        send_waiting(&mut can, &Frame::data(Id::Standard(2), &[]).unwrap(), 10).unwrap();
    }

    #[test]
    fn it_says_what_is_wrong_from_its_status() {
        let mut can = started(Mode::Normal);
        can.regs().status = ESTAT_ERROR_ACTIVE << SR_ESTAT_SHIFT;
        assert_eq!(can.state().0, State::ErrorActive);
        can.regs().status = ESTAT_ERROR_ACTIVE << SR_ESTAT_SHIFT | SR_ERRWRN;
        assert_eq!(can.state().0, State::ErrorWarning);
        can.regs().status = ESTAT_ERROR_PASSIVE << SR_ESTAT_SHIFT;
        assert_eq!(can.state().0, State::ErrorPassive);
        can.regs().status = ESTAT_BUS_OFF << SR_ESTAT_SHIFT;
        assert_eq!(can.state().0, State::BusOff);
        assert_eq!(
            send_waiting(&mut can, &Frame::data(Id::Standard(1), &[]).unwrap(), 10),
            Err(CanError::BusOff)
        );
        can.stop().unwrap();
        assert_eq!(can.state().0, State::Stopped);
    }

    #[test]
    fn listening_only_sends_nothing_and_a_full_fifo_is_told_of() {
        let mut can = started(Mode::ListenOnly);
        assert_eq!(
            send_waiting(&mut can, &Frame::data(Id::Standard(1), &[]).unwrap(), 10),
            Err(CanError::Unsupported)
        );
        let mut can = started(Mode::Normal);
        can.regs().status = SR_TXFLL;
        assert_eq!(
            send_waiting(&mut can, &Frame::data(Id::Standard(1), &[]).unwrap(), 10),
            Err(CanError::Busy)
        );
        assert!(!can.take_overrun());
        can.regs().isr |= INT_RXOFLW;
        assert!(can.take_overrun());
        assert!(!can.take_overrun());
    }
}
