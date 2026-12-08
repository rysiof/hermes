//! Nordic's RNG on the nRF51 and nRF52, `nordic,nrf-rng`, as Zephyr's `entropy_nrf5`: a byte at a time in
//! VALUE, each said by EVENTS_VALRDY, while TASKS_START has it running. Polled, where Zephyr's keeps pools
//! filled from its interrupt: a byte is 167 µs, or 660 µs with bias correction, which is short enough to wait.

use super::{EntropyError, POLLS};
use crate::regs::Regs;

pub const TASKS_START: usize = 0x000;
pub const TASKS_STOP: usize = 0x004;
pub const EVENTS_VALRDY: usize = 0x100;
pub const SHORTS: usize = 0x200;
pub const INTENCLR: usize = 0x308;
pub const CONFIG: usize = 0x504;
pub const VALUE: usize = 0x508;

/// CONFIG's DERCEN: bias correction, so that ones and zeros come equally.
pub const CONFIG_DERCEN: u32 = 1;
const INT_VALRDY: u32 = 1;

pub struct NrfRng<R: Regs> {
    regs: R,
}

impl<R: Regs> NrfRng<R> {
    /// Stopped, its interrupt off, with no shortcut stopping it after a byte, and bias correction as asked.
    pub fn new(mut regs: R, bias_correction: bool) -> Self {
        regs.write(TASKS_STOP, 1);
        regs.write(INTENCLR, INT_VALRDY);
        regs.write(SHORTS, 0);
        regs.write(CONFIG, if bias_correction { CONFIG_DERCEN } else { 0 });
        Self { regs }
    }

    /// Fills all of `buffer`, starting the generator for it and stopping it after.
    pub fn fill(&mut self, buffer: &mut [u8]) -> Result<(), EntropyError> {
        if buffer.is_empty() {
            return Ok(());
        }
        // A byte that was ready from before is one somebody else may have had.
        self.clear_valrdy();
        self.regs.write(TASKS_START, 1);
        let result = self.take(buffer);
        self.regs.write(TASKS_STOP, 1);
        result
    }

    fn take(&mut self, buffer: &mut [u8]) -> Result<(), EntropyError> {
        for byte in buffer {
            let mut polls = 0;
            while self.regs.read(EVENTS_VALRDY) == 0 {
                polls += 1;
                if polls == POLLS {
                    return Err(EntropyError::Failed);
                }
            }
            // VALUE before the event's cleared: a byte that comes between is passed over, never taken twice.
            *byte = self.regs.read(VALUE) as u8;
            self.clear_valrdy();
        }
        Ok(())
    }

    /// Clears the event, and reads it back, as nrfx does: on an nRF52 the Cortex-M4's write buffer can otherwise
    /// let the next look at it come first, and see the byte just taken as a new one. The nRF51's M0 and QEMU's
    /// model don't buffer, so there it's only *model*.
    fn clear_valrdy(&mut self) {
        self.regs.write(EVENTS_VALRDY, 0);
        let _ = self.regs.read(EVENTS_VALRDY);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec::Vec;

    /// The RNG as its product specification has it, a byte every few looks while it runs, the bytes counting up
    /// from 1. A byte isn't made while one is ready, so that every look, the read back after a clear among them,
    /// keeps the sequence whole.
    struct Model {
        running: bool,
        ready: u32,
        value: u8,
        next: u8,
        looks: u32,
        every: u32,
        config: u32,
        inten: u32,
        shorts: u32,
        starts: u32,
        /// A write to EVENTS_VALRDY still in a Cortex-M4's write buffer, which the next look at it doesn't see yet:
        /// it lands as that look is answered.
        buffered: Option<u32>,
    }

    impl Model {
        fn new(every: u32) -> Self {
            Self {
                running: false,
                ready: 0,
                value: 0,
                next: 1,
                looks: 0,
                every,
                config: 0,
                inten: INT_VALRDY,
                shorts: 1,
                starts: 0,
                buffered: None,
            }
        }
    }

    impl Regs for &mut Model {
        fn read(&mut self, offset: usize) -> u32 {
            match offset {
                EVENTS_VALRDY => {
                    if let Some(value) = self.buffered.take() {
                        let before = self.ready;
                        self.ready = value;
                        return before;
                    }
                    if self.running && self.ready == 0 && self.every != u32::MAX {
                        self.looks += 1;
                        if self.looks >= self.every {
                            self.looks = 0;
                            self.value = self.next;
                            self.next = self.next.wrapping_add(1);
                            self.ready = 1;
                        }
                    }
                    self.ready
                }
                VALUE => u32::from(self.value),
                CONFIG => self.config,
                _ => panic!("read of {offset:#x}"),
            }
        }

        fn write(&mut self, offset: usize, value: u32) {
            match offset {
                TASKS_START => {
                    self.running = true;
                    self.starts += 1;
                }
                TASKS_STOP => self.running = false,
                EVENTS_VALRDY => self.buffered = Some(value),
                SHORTS => self.shorts = value,
                INTENCLR => self.inten &= !value,
                CONFIG => self.config = value,
                _ => panic!("write of {offset:#x}"),
            }
        }
    }

    #[test]
    fn it_starts_stopped_quiet_and_as_configured() {
        let mut model = Model::new(3);
        model.running = true;
        NrfRng::new(&mut model, true);
        assert!(!model.running);
        assert_eq!((model.inten, model.shorts, model.config), (0, 0, CONFIG_DERCEN));
        NrfRng::new(&mut model, false);
        assert_eq!(model.config, 0);
    }

    #[test]
    fn each_byte_is_a_new_one_and_it_stops_after() {
        let mut model = Model::new(3);
        let mut buffer = [0u8; 5];
        NrfRng::new(&mut model, false).fill(&mut buffer).unwrap();
        assert_eq!(buffer, [1, 2, 3, 4, 5]);
        assert!(!model.running);
        let mut more = [0u8; 2];
        NrfRng::new(&mut model, false).fill(&mut more).unwrap();
        assert_eq!(more, [6, 7]);
        assert_eq!(model.starts, 2);
    }

    #[test]
    fn a_byte_ready_from_before_isnt_taken() {
        let mut model = Model::new(4);
        model.ready = 1;
        model.value = 0x55;
        let mut buffer = [0u8; 3];
        NrfRng::new(&mut model, false).fill(&mut buffer).unwrap();
        assert_eq!(buffer, [1, 2, 3]);
    }

    #[test]
    fn nothing_asked_for_doesnt_start_it() {
        let mut model = Model::new(1);
        NrfRng::new(&mut model, false).fill(&mut []).unwrap();
        assert_eq!(model.starts, 0);
    }

    #[test]
    fn a_generator_that_never_gives_a_byte_fails_and_is_stopped() {
        let mut model = Model::new(u32::MAX);
        let mut buffer = [0u8; 1];
        assert_eq!(
            NrfRng::new(&mut model, false).fill(&mut buffer),
            Err(EntropyError::Failed)
        );
        assert!(!model.running);
    }

    #[test]
    fn a_long_fill_has_every_byte_in_order() {
        let mut model = Model::new(1);
        let mut buffer = [0u8; 600];
        NrfRng::new(&mut model, false).fill(&mut buffer).unwrap();
        let expected: Vec<u8> = (1..=600u32).map(|n| (n % 256) as u8).collect();
        assert_eq!(buffer[..], expected[..]);
    }
}
