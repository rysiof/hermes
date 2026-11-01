//! ARM's PL330, as Zephyr's `dma_pl330`, which runs programs. What they say is
//! `hermes_kcore::dma::pl330`. A channel's program is in memory of its own, with an event at its end whose
//! number is the channel's. Everything that goes wrong is one line, the abort, whatever channel it was.
//!
//! QEMU's model runs a whole program in the write that starts it, so that's all anything sees of how it
//! goes, and doesn't report anything failing on the bus. Only instructions can fault. It has
//! peripheral request lines that aren't connected to anything on a Zynq, so they never ask it to wait.

use super::{Controller, DeviceMemory, Hardware, clean_for_device, device_address, read32, write32};
use crate::bus::IrqCell;
use hermes_kcore::dma::pl330::{capabilities, dmago_words, dmakill_word, dmakill_word_manager, program};
use hermes_kcore::dma::{Block, Capabilities, DmaError, Invalid, Setup};
use hermes_kcore::irq::IrqClaim;

const INTEN: usize = 0x020;
const INTCLR: usize = 0x02c;
const FSRD: usize = 0x030;
const FTRD: usize = 0x038;
const FSRC: usize = 0x034;
const FTR: usize = 0x040;
const CSR: usize = 0x100;
const CSR_STRIDE: usize = 8;
const CSR_STATE: u32 = 0xf;
const STATE_STOPPED: u32 = 0;
const DBGSTATUS: usize = 0xd00;
const DBGCMD: usize = 0xd04;
const DBGINST0: usize = 0xd08;
const DBGINST1: usize = 0xd0c;
const PERIPHERAL_ID0: usize = 0xfe0;
const ID0: u32 = 0x30;

const PROGRAM: usize = hermes_config::DMA_PL330_PROGRAM_SIZE as usize;

#[repr(C, align(32))]
#[derive(Clone, Copy)]
pub struct Program([u8; PROGRAM]);

pub struct Engine<const CHANNELS: usize> {
    base: usize,
    slots: u8,
    programs: DeviceMemory<Program, CHANNELS>,
    replacement: IrqCell<Option<&'static [u8]>>,
}

impl<const CHANNELS: usize> Engine<CHANNELS> {
    pub const fn new(base: usize, slots: u8) -> Self {
        Self {
            base,
            slots,
            programs: DeviceMemory::new([Program([0; PROGRAM]); CHANNELS]),
            replacement: IrqCell::new(None),
        }
    }

    /// Checks that it's there, and has each channel's event raise an interrupt.
    pub fn init(&self) -> Result<(), i32> {
        if read32(self.base + PERIPHERAL_ID0) != ID0 {
            return Err(-19);
        }
        write32(self.base + INTEN, (1 << CHANNELS) - 1);
        Ok(())
    }

    /// Says something to it through its debug registers: the manager's way of starting a channel, and the only
    /// way to stop one. The first's never going to be busy for long, as only this uses them.
    fn debug(&self, first: u32, second: u32) {
        while read32(self.base + DBGSTATUS) & 1 != 0 {
            core::hint::spin_loop();
        }
        write32(self.base + DBGINST0, first);
        write32(self.base + DBGINST1, second);
        write32(self.base + DBGCMD, 0);
    }

    fn go(&self, channel: u32, length: usize) {
        let code = &self.programs.channel(channel).0;
        clean_for_device(code.as_ptr(), length);
        let (first, second) = dmago_words(channel, device_address(code.as_ptr() as usize) as u32);
        self.debug(first, second);
    }

    /// Runs what it's given as a program, in place of anything made from a configuration, for whatever nothing
    /// else can do. It has to end with the channel's own event, for anything to hear of it.
    pub fn run_program(&self, channel: u32, code: &[u8]) {
        self.programs.channel(channel).0[..code.len()].copy_from_slice(code);
        self.go(channel, code.len());
    }

    /// Whatever's started next runs this instead of what it was configured with: how to have a
    /// program that faults, as nothing that this makes from a configuration should.
    pub fn replace_next_program(&self, code: &'static [u8]) {
        self.replacement.with(|slot| *slot = Some(code));
    }

    fn fault_type(&self, channel: u32) -> u32 {
        read32(self.base + FTR + channel as usize * 4)
    }
}

impl<const CHANNELS: usize> Hardware for Engine<CHANNELS> {
    fn capabilities(&self) -> Capabilities {
        capabilities(CHANNELS as u32, hermes_config::DMA_MAX_BLOCKS as usize, self.slots)
    }

    fn start_block(&self, channel: u32, setup: &Setup, block: &Block) -> Result<(), DmaError> {
        self.start_chain(channel, setup, core::slice::from_ref(block))
    }

    fn start_chain(&self, channel: u32, setup: &Setup, blocks: &[Block]) -> Result<(), DmaError> {
        if let Some(code) = self.replacement.with(|slot| slot.take()) {
            self.run_program(channel, code);
            return Ok(());
        }
        let code = &mut self.programs.channel(channel).0;
        // A chain with this much in it doesn't fit, and that's only known by trying.
        let length = program(code, setup, blocks, channel as u8).map_err(|_| Invalid::TooManyBlocks)?;
        self.go(channel, length);
        Ok(())
    }

    fn stop(&self, channel: u32) {
        self.debug(dmakill_word(channel), 0);
    }

    fn is_busy(&self, channel: u32) -> bool {
        read32(self.base + CSR + channel as usize * CSR_STRIDE) & CSR_STATE != STATE_STOPPED
    }
}

impl<const CHANNELS: usize> Controller<Engine<CHANNELS>, CHANNELS> {
    /// A channel's event.
    pub fn on_event(&self, channel: u32) -> IrqClaim {
        write32(self.hardware().base + INTCLR, 1 << channel);
        self.on_done(channel);
        IrqClaim::Handled
    }

    /// A channel, or more than one, has faulted, which only ends with being killed.
    pub fn on_abort(&self) -> IrqClaim {
        let base = self.hardware().base;
        let manager = read32(base + FSRD);
        let faulted = read32(base + FSRC);
        if manager | faulted == 0 {
            return IrqClaim::NotMine;
        }
        // Nothing here should ever have this, as a channel's only told to start when it's stopped. It's still got to go.
        if manager != 0 {
            let _ = read32(base + FTRD);
            self.hardware().debug(dmakill_word_manager(), 0);
        }
        for channel in 0..CHANNELS as u32 {
            if faulted & 1 << channel != 0 {
                let code = self.hardware().fault_type(channel);
                self.hardware().stop(channel);
                self.on_error(channel, DmaError::Fault(code));
            }
        }
        IrqClaim::Handled
    }
}

macro_rules! define_pl330 {
    ($node:ident) => {
        pub mod $node {
            use super::*;
            use crate::dma::DmaRef;
            use hermes_kcore::device::Device;

            const CHANNELS: usize = hermes_dt::nodes::$node::DMA_CHANNELS as usize;

            pub static CONTROLLER: Controller<Engine<CHANNELS>, CHANNELS> = Controller::new(Engine::new(
                hermes_dt::nodes::$node::REG_ADDR,
                hermes_dt::nodes::$node::DMA_REQUESTS as u8,
            ));
            static API: DmaRef = &CONTROLLER;

            fn init(_device: &'static Device) -> Result<(), i32> {
                CONTROLLER.hardware().init()
            }

            pub fn abort(_arg: usize) -> IrqClaim {
                CONTROLLER.on_abort()
            }

            /// `arg` is the channel, and so its event.
            pub fn event(arg: usize) -> IrqClaim {
                CONTROLLER.on_event(arg as u32)
            }

            hermes_kcore::device_define!(
                pub DEVICE,
                node = hermes_dt::nodes::$node,
                level = PreKernel1,
                init = init,
                api = &API,
            );
        }
    };
}

hermes_dt::dt_foreach_okay_arm_pl330!(define_pl330);
