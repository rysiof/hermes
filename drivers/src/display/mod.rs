//! Displays. What one is is in `hermes_kcore::display`.

pub use hermes_kcore::display::{Capabilities, Display, DisplayError, PixelFormat, Rect};

/// How to find a display, by its class alone.
pub type DisplayRef = &'static dyn Display;

#[cfg(CONFIG_DISPLAY_BOCHS)]
pub mod bochs;
#[cfg(CONFIG_QEMU_RAMFB_DISPLAY)]
pub mod ramfb;

#[cfg(CONFIG_DISPLAY_VIRTIO_GPU)]
pub mod virtio_gpu {
    //! A screen on virtio's GPU, of the size its node says, at the top left of the device's first scanout.

    use super::*;
    use crate::virtio::{DmaBlock, Memory, Transport, TryLock, find};
    use hermes_kcore::virtio::gpu::{VirtioGpu, memory_for};
    use hermes_kcore::virtio::{DEVICE_GPU, VirtioError};

    pub struct Screen {
        gpu: TryLock<Option<VirtioGpu<Transport, Memory>>>,
        capabilities: Capabilities,
    }

    impl Screen {
        pub const fn new(width: u32, height: u32) -> Self {
            Self {
                gpu: TryLock::new(None),
                capabilities: Capabilities {
                    width,
                    height,
                    format: PixelFormat::Xrgb8888,
                },
            }
        }

        fn start(&self, memory: Memory) -> Result<(), VirtioError> {
            let gpu = VirtioGpu::new(
                find(DEVICE_GPU)?,
                memory,
                self.capabilities.width,
                self.capabilities.height,
            )?;
            *self.gpu.try_lock().ok_or(VirtioError::Full)? = Some(gpu);
            Ok(())
        }

        /// What the device says its first scanout really is.
        pub fn scanout(&self) -> Result<Option<(u32, u32)>, DisplayError> {
            let gpu = self.gpu.try_lock().ok_or(DisplayError::Busy)?;
            Ok(gpu.as_ref().ok_or(DisplayError::Device)?.scanout())
        }
    }

    impl Display for Screen {
        fn capabilities(&self) -> Capabilities {
            self.capabilities
        }

        fn write(&self, rect: Rect, pitch: u32, pixels: &[u8]) -> Result<(), DisplayError> {
            let mut gpu = self.gpu.try_lock().ok_or(DisplayError::Busy)?;
            gpu.as_mut().ok_or(DisplayError::Device)?.write(rect, pitch, pixels)
        }

        fn set_blanking(&self, blank: bool) -> Result<(), DisplayError> {
            let mut gpu = self.gpu.try_lock().ok_or(DisplayError::Busy)?;
            gpu.as_mut().ok_or(DisplayError::Device)?.set_blanking(blank)
        }
    }

    macro_rules! define_virtio_gpu {
        ($node:ident) => {
            pub mod $node {
                use super::*;
                use hermes_dt::nodes::$node as node;
                use hermes_kcore::device::Device;

                static BLOCK: DmaBlock<{ memory_for(node::WIDTH, node::HEIGHT) }> = DmaBlock::new();
                pub static SCREEN: Screen = Screen::new(node::WIDTH, node::HEIGHT);
                static API: DisplayRef = &SCREEN;

                fn init(_device: &'static Device) -> Result<(), i32> {
                    SCREEN.start(BLOCK.memory()).map_err(VirtioError::code)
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

    hermes_dt::dt_foreach_okay_virtio_device16!(define_virtio_gpu);
}
