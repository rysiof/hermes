//! QEMU's `ramfb`, Zephyr's `QEMU_RAMFB_DISPLAY`: a framebuffer in the guest's own RAM, which QEMU is told about
//! once, through `fw_cfg`'s `etc/ramfb`, and then shows at each refresh. There are no registers and nothing to
//! flush: pixels are copied into it. Here it's a static of the image, in XRGB8888, the node's size, where Zephyr's
//! is a reserved region named by `memory-region`: what the CPU writes is ordinary cacheable memory, cleaned
//! for a device that can't see into the cache, which QEMU can.

use super::*;
use crate::bus::BusLock;
use crate::ethernet::dma::{DmaBlock, Memory};
use crate::firmware::fw_cfg::{self, FwCfgError};
use hermes_kcore::virtio::SharedMemory;

/// The memory a DMA transfer to `fw_cfg` goes through: its descriptor and ramfb's settings.
pub const TRANSFER: usize = 64;

pub struct Screen {
    /// Held for a whole rectangle's copy, which is too long to hold interrupts off for: none uses it.
    framebuffer: BusLock<Option<Memory>>,
    capabilities: Capabilities,
}

impl Screen {
    pub const fn new(width: u32, height: u32) -> Self {
        Self {
            framebuffer: BusLock::new(None),
            capabilities: Capabilities {
                width,
                height,
                format: PixelFormat::Xrgb8888,
            },
        }
    }

    /// Tells QEMU where the framebuffer is, through `fw_cfg`, then keeps it.
    pub fn start(&self, port: impl fw_cfg::Port, mut transfer: Memory, framebuffer: Memory) -> Result<(), FwCfgError> {
        let Capabilities { width, height, .. } = self.capabilities;
        if framebuffer.size() < width as usize * height as usize * 4 {
            return Err(FwCfgError::TooBig);
        }
        let address = framebuffer.base();
        fw_cfg::with(port, |port| {
            hermes_kcore::fw_cfg::start_ramfb(port, &mut transfer, address, width, height)
        })??;
        *self.framebuffer.lock().ok_or(FwCfgError::Busy)? = Some(framebuffer);
        Ok(())
    }
}

impl Display for Screen {
    fn capabilities(&self) -> Capabilities {
        self.capabilities
    }

    fn write(&self, rect: Rect, pitch: u32, pixels: &[u8]) -> Result<(), DisplayError> {
        let caps = self.capabilities;
        hermes_kcore::display::check(&caps, &rect, pitch, pixels.len())?;
        let mut framebuffer = self.framebuffer.lock().ok_or(DisplayError::Busy)?;
        let framebuffer = framebuffer.as_mut().ok_or(DisplayError::Device)?;
        let width = rect.width as usize * 4;
        for row in 0..rect.height as usize {
            let from = &pixels[row * pitch as usize * 4..][..width];
            let at = ((rect.y as usize + row) * caps.width as usize + rect.x as usize) * 4;
            framebuffer.write(at, from);
        }
        Ok(())
    }

    /// Not something ramfb has.
    fn set_blanking(&self, _blank: bool) -> Result<(), DisplayError> {
        Err(DisplayError::NotSupported)
    }
}

/// The transport to the node's `firmware`: a machine has one kind or the other.
#[cfg(CONFIG_QEMU_FWCFG_IOPORT)]
fn port(address: usize) -> fw_cfg::IoPort {
    fw_cfg::IoPort(address as u16)
}

#[cfg(all(CONFIG_QEMU_FWCFG_MMIO, not(CONFIG_QEMU_FWCFG_IOPORT)))]
fn port(address: usize) -> fw_cfg::Mmio {
    fw_cfg::Mmio(address)
}

macro_rules! define_ramfb {
    ($node:ident) => {
        pub mod $node {
            use super::*;
            use hermes_dt::nodes::$node as node;
            use hermes_kcore::device::Device;

            static TRANSFER_BLOCK: DmaBlock<TRANSFER> = DmaBlock::new();
            static FRAMEBUFFER: DmaBlock<{ node::WIDTH as usize * node::HEIGHT as usize * 4 }> = DmaBlock::new();
            pub static SCREEN: Screen = Screen::new(node::WIDTH, node::HEIGHT);
            static API: DisplayRef = &SCREEN;

            fn init(_device: &'static Device) -> Result<(), i32> {
                const EIO: i32 = -5;
                let transfer = TRANSFER_BLOCK.take().ok_or(EIO)?;
                let framebuffer = FRAMEBUFFER.take().ok_or(EIO)?;
                SCREEN
                    .start(port(node::FIRMWARE::REG_ADDR), transfer, framebuffer)
                    .map_err(FwCfgError::code)
            }

            hermes_kcore::device_define!(
                pub DEVICE,
                node = hermes_dt::nodes::$node,
                level = PostKernel,
                init = init,
                api = &API,
            );
        }
    };
}

hermes_dt::dt_foreach_okay_qemu_ramfb!(define_ramfb);
