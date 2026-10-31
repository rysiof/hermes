//! ARM's PL080 and PL081, of which the words are in `hermes_kcore::dma::pl08x`. An MPS2 has four PL081s, of two
//! channels each, each with a Master Security Controller between it and the bus.
//!
//! QEMU's model does a whole chain in the write that enables a channel. It has no way to report a bus error, and
//! nothing can raise a peripheral's request line: flow controllers of 1 and 2 never move a byte, and those of 4
//! and up stop QEMU itself. See `docs/DESIGN.md` §7.24 for all it doesn't do. The `H` and `A` bits here are for
//! real hardware, and can't be tested on QEMU, which takes no time to do anything.

use super::{Controller, DeviceMemory, Hardware, clean_for_device, device_address, read32, write32};
use hermes_kcore::dma::pl08x::{
    CONF_A, CONF_E, CONF_H, Lli, MAX_TRANSFERS, capabilities, configuration, items_for_block,
};
use hermes_kcore::dma::{Block, Capabilities, DmaError, Setup};
use hermes_kcore::irq::IrqClaim;

const INT_TC_STATUS: usize = 0x004;
const INT_TC_CLEAR: usize = 0x008;
const INT_ERROR_STATUS: usize = 0x00c;
const INT_ERROR_CLEAR: usize = 0x010;
const CONFIGURATION: usize = 0x030;
const CHANNELS_START: usize = 0x100;
const CHANNEL_STRIDE: usize = 0x20;
const SRC: usize = 0x00;
const DST: usize = 0x04;
const LLI: usize = 0x08;
const CTRL: usize = 0x0c;
const CONF: usize = 0x10;
const PERIPHERAL_ID0: usize = 0xfe0;
const CONFIGURATION_ENABLE: u32 = 1;

const ID_PL080: u32 = 0x80;
const ID_PL081: u32 = 0x81;

/// Items of a chain, for each channel. A block over 4095 data units takes more than one.
const ITEMS: usize = (hermes_config::DMA_MAX_BLOCKS as usize) * 2;

#[repr(C, align(16))]
#[derive(Clone, Copy)]
pub struct Items([Lli; ITEMS]);

pub struct Engine<const CHANNELS: usize> {
    base: usize,
    items: DeviceMemory<Items, CHANNELS>,
}

impl<const CHANNELS: usize> Engine<CHANNELS> {
    pub const fn new(base: usize) -> Self {
        Self {
            base,
            items: DeviceMemory::new(
                [Items(
                    [Lli {
                        source: 0,
                        dest: 0,
                        next: 0,
                        control: 0,
                    }; ITEMS],
                ); CHANNELS],
            ),
        }
    }

    fn channel_register(&self, channel: u32, offset: usize) -> usize {
        self.base + CHANNELS_START + channel as usize * CHANNEL_STRIDE + offset
    }

    /// Checks it's what it's said to be, that it has that many channels, and turns it on.
    pub fn init(&self) -> Result<(), i32> {
        let channels = match read32(self.base + PERIPHERAL_ID0) & 0xff {
            ID_PL080 => 8,
            ID_PL081 => 2,
            _ => return Err(-19),
        };
        if CHANNELS != channels {
            return Err(-22);
        }
        write32(self.base + INT_TC_CLEAR, 0xff);
        write32(self.base + INT_ERROR_CLEAR, 0xff);
        write32(self.base + CONFIGURATION, CONFIGURATION_ENABLE);
        Ok(())
    }

    /// Writes what the hardware reads for itself, and has it start at the first. All but that one's read from memory.
    fn go(&self, channel: u32, setup: &Setup, items: &[Lli]) {
        let first = items[0];
        clean_for_device(items.as_ptr(), items.len());
        write32(self.channel_register(channel, SRC), first.source);
        write32(self.channel_register(channel, DST), first.dest);
        write32(self.channel_register(channel, LLI), first.next);
        write32(self.channel_register(channel, CTRL), first.control);
        write32(self.channel_register(channel, CONF), configuration(setup) | CONF_E);
        // QEMU's model only looks at its interrupt lines after a write to a register that's not a channel's. It's
        // done everything by the time that write returns, and it would have nothing to tell anyone until the
        // next one, which could be never. This changes nothing, on it or on a real one.
        write32(self.base + CONFIGURATION, CONFIGURATION_ENABLE);
    }
}

/// How many items a block takes.
fn items_needed(setup: &Setup, block: &Block) -> usize {
    (block.size / usize::from(setup.source_data_size)).div_ceil(MAX_TRANSFERS)
}

impl<const CHANNELS: usize> Hardware for Engine<CHANNELS> {
    fn capabilities(&self) -> Capabilities {
        capabilities(CHANNELS as u32, hermes_config::DMA_MAX_BLOCKS as usize, ITEMS)
    }

    fn start_block(&self, channel: u32, setup: &Setup, block: &Block) -> Result<(), DmaError> {
        self.start_chain(channel, setup, core::slice::from_ref(block))
    }

    fn start_chain(&self, channel: u32, setup: &Setup, blocks: &[Block]) -> Result<(), DmaError> {
        let items = &mut self.items.channel(channel).0;
        let base = device_address(items.as_ptr() as usize) as u32;
        let address = |index: usize| base + (index * size_of::<Lli>()) as u32;
        let mut used = 0;
        for (index, block) in blocks.iter().enumerate() {
            let needed = items_needed(setup, block);
            let after = (index + 1 < blocks.len()).then(|| address(used + needed));
            let here = used;
            used += items_for_block(setup, block, &mut items[here..], |at| address(here + at), after)?;
        }
        self.go(channel, setup, &items[..used]);
        Ok(())
    }

    /// `H`: it stops taking requests and lets go of what's in its FIFO, which `A` says is over. Then it can be
    /// turned off without losing anything, which is what [`Hardware::is_busy`] does.
    fn stop(&self, channel: u32) {
        let register = self.channel_register(channel, CONF);
        write32(register, read32(register) | CONF_H);
    }

    fn is_busy(&self, channel: u32) -> bool {
        let register = self.channel_register(channel, CONF);
        let conf = read32(register);
        if conf & CONF_E == 0 {
            return false;
        }
        if conf & CONF_H != 0 && conf & CONF_A == 0 {
            write32(register, conf & !(CONF_E | CONF_H));
            return false;
        }
        true
    }

    fn suspend_chain(&self, channel: u32) -> Result<(), DmaError> {
        let register = self.channel_register(channel, CONF);
        write32(register, read32(register) | CONF_H);
        Ok(())
    }

    fn resume_chain(&self, channel: u32) -> Result<(), DmaError> {
        let register = self.channel_register(channel, CONF);
        write32(register, read32(register) & !CONF_H);
        Ok(())
    }
}

impl<const CHANNELS: usize> Controller<Engine<CHANNELS>, CHANNELS> {
    /// The line that's any channel's anything. Nothing's masked that's ever been asked for.
    pub fn on_interrupt(&self) -> IrqClaim {
        let base = self.hardware().base;
        let done = read32(base + INT_TC_STATUS);
        let failed = read32(base + INT_ERROR_STATUS);
        if done | failed == 0 {
            return IrqClaim::NotMine;
        }
        write32(base + INT_TC_CLEAR, done);
        write32(base + INT_ERROR_CLEAR, failed);
        for channel in 0..CHANNELS as u32 {
            if failed & 1 << channel != 0 {
                self.on_error(channel, DmaError::Bus);
            } else if done & 1 << channel != 0 {
                self.on_done(channel);
            }
        }
        IrqClaim::Handled
    }
}

macro_rules! define_pl08x {
    ($node:ident) => {
        pub mod $node {
            use super::*;
            use crate::dma::DmaRef;
            use hermes_kcore::device::Device;

            const CHANNELS: usize = hermes_dt::nodes::$node::DMA_CHANNELS as usize;

            pub static CONTROLLER: Controller<Engine<CHANNELS>, CHANNELS> =
                Controller::new(Engine::new(hermes_dt::nodes::$node::REG_ADDR));
            static API: DmaRef = &CONTROLLER;

            fn init(_device: &'static Device) -> Result<(), i32> {
                CONTROLLER.hardware().init()
            }

            pub fn interrupt(_arg: usize) -> IrqClaim {
                CONTROLLER.on_interrupt()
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

hermes_dt::dt_foreach_okay_arm_pl08x!(define_pl08x);
