//! SiFive's PDMA, on an FU540, as Linux's `sf-pdma`, with the words in `hermes_kcore::dma::pdma`. It has four
//! channels, which each have to be claimed, and are done with a block when told so: there's no chain, so one
//! that's asked for runs a block at a time, from the interrupt. Each has two lines: done, and error.
//!
//! QEMU's model does a whole block in the write that starts it, and has one way to fail, which is a read and a write
//! size that differ: the manual doesn't say what real ones do with that. It reports nothing from the bus.

use super::{Controller, Hardware, read32, write32};
use hermes_kcore::dma::pdma::{
    CONTROL_CLAIM, CONTROL_DONE, CONTROL_DONE_IE, CONTROL_ERROR, CONTROL_ERROR_IE, CONTROL_RUN, capabilities,
    next_config,
};
use hermes_kcore::dma::{Block, Capabilities, DmaError, Setup};
use hermes_kcore::irq::IrqClaim;

const CHANNEL_STRIDE: usize = 0x1000;
const CONTROL: usize = 0x000;
const NEXT_CONFIG: usize = 0x004;
const NEXT_BYTES: usize = 0x008;
const NEXT_DEST: usize = 0x010;
const NEXT_SOURCE: usize = 0x018;
const EXEC_BYTES: usize = 0x108;

/// What it's told each time, with these bits set: claimed, whichever else, and asked to say when it's over.
const CLAIMED: u32 = CONTROL_CLAIM | CONTROL_DONE_IE | CONTROL_ERROR_IE;

pub struct Engine {
    base: usize,
}

impl Engine {
    pub const fn new(base: usize) -> Self {
        Self { base }
    }

    fn register(&self, channel: u32, offset: usize) -> usize {
        self.base + channel as usize * CHANNEL_STRIDE + offset
    }

    fn write64(&self, channel: u32, offset: usize, value: u64) {
        write32(self.register(channel, offset), value as u32);
        write32(self.register(channel, offset + 4), (value >> 32) as u32);
    }
}

impl Hardware for Engine {
    fn capabilities(&self) -> Capabilities {
        capabilities(hermes_config::DMA_MAX_BLOCKS as usize)
    }

    fn channel_requested(&self, channel: u32) {
        write32(self.register(channel, CONTROL), CLAIMED);
    }

    fn channel_released(&self, channel: u32) {
        write32(self.register(channel, CONTROL), 0);
    }

    fn start_block(&self, channel: u32, setup: &Setup, block: &Block) -> Result<(), DmaError> {
        write32(self.register(channel, NEXT_CONFIG), next_config(setup));
        self.write64(channel, NEXT_BYTES, block.size as u64);
        self.write64(channel, NEXT_DEST, block.dest);
        self.write64(channel, NEXT_SOURCE, block.source);
        write32(self.register(channel, CONTROL), CLAIMED | CONTROL_RUN);
        Ok(())
    }

    /// Run off, and it stops. The next start has it from the top.
    fn stop(&self, channel: u32) {
        write32(self.register(channel, CONTROL), CLAIMED);
    }

    fn is_busy(&self, channel: u32) -> bool {
        let control = read32(self.register(channel, CONTROL));
        control & CONTROL_RUN != 0 && control & CONTROL_ERROR == 0
    }

    fn remaining(&self, channel: u32) -> Option<u64> {
        if self.is_busy(channel) {
            let register = self.register(channel, EXEC_BYTES);
            Some(u64::from(read32(register + 4)) << 32 | u64::from(read32(register)))
        } else {
            None
        }
    }
}

impl<const CHANNELS: usize> Controller<Engine, CHANNELS> {
    /// Done on channel `arg`, or if it's odd, an error.
    pub fn on_interrupt(&self, channel: u32) -> IrqClaim {
        let register = self.hardware().register(channel, CONTROL);
        let control = read32(register);
        if control & (CONTROL_DONE | CONTROL_ERROR) == 0 {
            return IrqClaim::NotMine;
        }
        // Clearing those is what lowers both lines, and leaves it claimed and not running.
        write32(register, CLAIMED);
        if control & CONTROL_ERROR != 0 {
            self.on_error(channel, DmaError::Fault(control));
        } else {
            self.on_done(channel);
        }
        IrqClaim::Handled
    }
}

macro_rules! define_pdma {
    ($node:ident) => {
        pub mod $node {
            use super::*;
            use crate::dma::DmaRef;
            use hermes_kcore::device::Device;

            const CHANNELS: usize = 4;

            pub static CONTROLLER: Controller<Engine, CHANNELS> = Controller::new(Engine::new(hermes_dt::nodes::$node::REG_ADDR));
            static API: DmaRef = &CONTROLLER;

            fn init(_device: &'static Device) -> Result<(), i32> {
                Ok(())
            }

            /// `arg` is the channel, whichever of its two lines it is.
            pub fn interrupt(arg: usize) -> IrqClaim {
                CONTROLLER.on_interrupt(arg as u32)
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

hermes_dt::dt_foreach_okay_sifive_fu540_c000_pdma!(define_pdma);
