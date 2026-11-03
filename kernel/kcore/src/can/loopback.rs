//! A CAN controller with no bus at all, as Zephyr's `can_loopback`. In loopback mode what's sent comes back,
//! and otherwise it goes nowhere and counts as sent. There's nobody else's word for any of this, so
//! it's for what's above a controller. It does CAN FD too, as Zephyr's does, with any data phase's timing that's
//! not nonsense.

use super::{CanChip, CanError, Capabilities, ErrorCounts, Frame, Mode, State, Timing};

/// As Zephyr's: any timing that's not nonsense.
const TIMING_MIN: Timing = Timing {
    sjw: 1,
    prop: 0,
    phase1: 1,
    phase2: 1,
    prescaler: 1,
};
const TIMING_MAX: Timing = Timing {
    sjw: 0xf,
    prop: 0,
    phase1: 0xf,
    phase2: 0xf,
    prescaler: 0xffff,
};

/// How many frames can wait to be taken out, which is about what real hardware holds.
const QUEUE: usize = 4;

pub struct Loopback {
    mode: Mode,
    started: bool,
    timing: Option<Timing>,
    data_timing: Option<Timing>,
    fd: bool,
    queue: [Option<Frame>; QUEUE],
    /// The oldest, and how many there are.
    head: usize,
    count: usize,
    overrun: bool,
}

impl Loopback {
    pub const fn new() -> Self {
        Self {
            mode: Mode::Normal,
            started: false,
            timing: None,
            data_timing: None,
            fd: false,
            queue: [None; QUEUE],
            head: 0,
            count: 0,
            overrun: false,
        }
    }
}

impl Default for Loopback {
    fn default() -> Self {
        Self::new()
    }
}

impl CanChip for Loopback {
    fn timing_min(&self) -> Timing {
        TIMING_MIN
    }

    fn timing_max(&self) -> Timing {
        TIMING_MAX
    }

    fn init(&mut self) -> Result<(), CanError> {
        Ok(())
    }

    fn set_timing(&mut self, timing: &Timing) -> Result<(), CanError> {
        if self.started {
            return Err(CanError::Started);
        }
        if !timing.is_within(&TIMING_MIN, &TIMING_MAX) {
            return Err(CanError::InvalidTiming);
        }
        self.timing = Some(*timing);
        Ok(())
    }

    fn set_mode(&mut self, mode: Mode) -> Result<(), CanError> {
        if self.started {
            return Err(CanError::Started);
        }
        self.mode = mode;
        Ok(())
    }

    fn start(&mut self) -> Result<(), CanError> {
        if self.started {
            return Err(CanError::Started);
        }
        self.started = true;
        Ok(())
    }

    fn stop(&mut self) -> Result<(), CanError> {
        if !self.started {
            return Err(CanError::Stopped);
        }
        self.started = false;
        self.count = 0;
        Ok(())
    }

    fn begin_send(&mut self, frame: &Frame) -> Result<(), CanError> {
        if !self.started {
            return Err(CanError::Stopped);
        }
        if frame.is_fd() && !self.fd {
            return Err(CanError::Unsupported);
        }
        match self.mode {
            Mode::ListenOnly => Err(CanError::Unsupported),
            Mode::Normal => Ok(()),
            Mode::Loopback => {
                if self.count == QUEUE {
                    self.overrun = true;
                    return Ok(());
                }
                self.queue[(self.head + self.count) % QUEUE] = Some(*frame);
                self.count += 1;
                Ok(())
            }
        }
    }

    fn send_finished(&mut self) -> bool {
        true
    }

    fn abort_send(&mut self) -> Result<(), CanError> {
        Ok(())
    }

    fn receive(&mut self) -> Result<Option<Frame>, CanError> {
        if self.count == 0 {
            return Ok(None);
        }
        let frame = self.queue[self.head].take();
        self.head = (self.head + 1) % QUEUE;
        self.count -= 1;
        Ok(frame)
    }

    fn take_overrun(&mut self) -> bool {
        core::mem::take(&mut self.overrun)
    }

    fn state(&mut self) -> (State, ErrorCounts) {
        let state = if self.started {
            State::ErrorActive
        } else {
            State::Stopped
        };
        (state, ErrorCounts::default())
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            fd: true,
            ..Capabilities::CLASSIC
        }
    }

    fn data_timing_min(&self) -> Option<Timing> {
        Some(TIMING_MIN)
    }

    fn data_timing_max(&self) -> Option<Timing> {
        Some(TIMING_MAX)
    }

    fn set_data_timing(&mut self, timing: &Timing) -> Result<(), CanError> {
        if self.started {
            return Err(CanError::Started);
        }
        if !timing.is_within(&TIMING_MIN, &TIMING_MAX) {
            return Err(CanError::InvalidTiming);
        }
        self.data_timing = Some(*timing);
        Ok(())
    }

    fn set_fd(&mut self, on: bool) -> Result<(), CanError> {
        if self.started {
            return Err(CanError::Started);
        }
        self.fd = on;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::can::Id;

    fn frame(id: u16) -> Frame {
        Frame::data(Id::Standard(id), &[]).unwrap()
    }

    #[test]
    fn only_in_loopback_does_anything_come_back() {
        let mut chip = Loopback::new();
        chip.start().unwrap();
        chip.begin_send(&frame(1)).unwrap();
        assert_eq!(chip.receive(), Ok(None));
        chip.stop().unwrap();
        chip.set_mode(Mode::Loopback).unwrap();
        chip.start().unwrap();
        chip.begin_send(&frame(2)).unwrap();
        assert_eq!(chip.receive(), Ok(Some(frame(2))));
    }

    #[test]
    fn what_does_not_fit_is_lost_and_told_of_and_the_rest_comes_in_order() {
        let mut chip = Loopback::new();
        chip.set_mode(Mode::Loopback).unwrap();
        chip.start().unwrap();
        for id in 0..=QUEUE as u16 {
            chip.begin_send(&frame(id)).unwrap();
        }
        assert!(chip.take_overrun());
        assert!(!chip.take_overrun());
        for id in 0..QUEUE as u16 {
            assert_eq!(chip.receive(), Ok(Some(frame(id))));
        }
        assert_eq!(chip.receive(), Ok(None));
    }

    #[test]
    fn stopped_it_refuses_and_forgets() {
        let mut chip = Loopback::new();
        assert_eq!(chip.begin_send(&frame(1)), Err(CanError::Stopped));
        assert_eq!(chip.stop(), Err(CanError::Stopped));
        chip.set_mode(Mode::Loopback).unwrap();
        chip.start().unwrap();
        assert_eq!(chip.start(), Err(CanError::Started));
        chip.begin_send(&frame(1)).unwrap();
        chip.stop().unwrap();
        chip.start().unwrap();
        assert_eq!(chip.receive(), Ok(None));
    }

    #[test]
    fn listening_only_sends_nothing() {
        let mut chip = Loopback::new();
        chip.set_mode(Mode::ListenOnly).unwrap();
        chip.start().unwrap();
        assert_eq!(chip.begin_send(&frame(1)), Err(CanError::Unsupported));
    }

    #[test]
    fn can_fd_frames_go_round_only_in_fd_mode_and_come_back_whole() {
        let mut chip = Loopback::new();
        chip.set_mode(Mode::Loopback).unwrap();
        chip.start().unwrap();
        let frame = Frame::fd(Id::Extended(0x1abc_def0), &[0x5a; 64])
            .unwrap()
            .with_brs()
            .unwrap();
        assert_eq!(chip.begin_send(&frame), Err(CanError::Unsupported));
        assert_eq!(chip.set_fd(true), Err(CanError::Started));
        chip.stop().unwrap();
        chip.set_fd(true).unwrap();
        chip.start().unwrap();
        chip.begin_send(&frame).unwrap();
        let back = chip.receive().unwrap().unwrap();
        assert_eq!(back, frame);
        assert!(back.brs() && back.is_fd());
        assert!(chip.capabilities().fd);
    }

    #[test]
    fn nothing_can_change_while_it_runs() {
        let mut chip = Loopback::new();
        chip.start().unwrap();
        let timing = Timing {
            sjw: 1,
            prop: 0,
            phase1: 1,
            phase2: 1,
            prescaler: 1,
        };
        assert_eq!(chip.set_timing(&timing), Err(CanError::Started));
        assert_eq!(chip.set_mode(Mode::Normal), Err(CanError::Started));
        assert_eq!(chip.set_data_timing(&timing), Err(CanError::Started));
        chip.stop().unwrap();
        assert_eq!(chip.set_data_timing(&timing), Ok(()));
        assert_eq!(chip.set_timing(&timing), Ok(()));
        let bad = Timing { sjw: 0, ..timing };
        assert_eq!(chip.set_timing(&bad), Err(CanError::InvalidTiming));
    }
}
