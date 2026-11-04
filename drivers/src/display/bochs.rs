//! QEMU's `bochs-display`, and its standard VGA, which has the same registers: Bochs' VBE extensions, in memory at
//! 0x500 of the second region as sixteen-bit registers, and a linear framebuffer in the first. No VGA, no BIOS: the
//! mode is set by the registers, at the devicetree's size and depth, and pixels are copied straight into video memory,
//! where QEMU's display finds them at its next refresh. There's no command to flush and nothing to wait for.
//!
//! The framebuffer is device memory on Arm, which takes only aligned accesses, so a pixel is written whole, as one
//! sixteen or thirty-two bit store.

use super::*;
use crate::pcie::{self, COMMAND_MEMORY, Ecam};
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use hermes_kcore::pcie::{BarKind, ConfigSpace};

const VENDOR: u16 = 0x1234;
const DEVICE: u16 = 0x1111;

const FRAMEBUFFER_BAR: u8 = 0;
const REGISTERS_BAR: u8 = 2;
/// Where the VBE registers are in the second region, each two bytes.
const VBE: usize = 0x500;
const VBE_ID: usize = 0;
const VBE_XRES: usize = 1;
const VBE_YRES: usize = 2;
const VBE_BPP: usize = 3;
const VBE_ENABLE: usize = 4;
const VBE_VIRT_WIDTH: usize = 6;
const VBE_X_OFFSET: usize = 8;
const VBE_Y_OFFSET: usize = 9;
const VBE_ENABLED: u16 = 0x01;
const VBE_LINEAR_FRAMEBUFFER: u16 = 0x40;
/// Versions of the interface from the first with a linear framebuffer: QEMU says 0xB0C5.
const VBE_IDS: core::ops::RangeInclusive<u16> = 0xb0c2..=0xb0c5;

/// Why the device couldn't be started, as an errno.
const ENODEV: i32 = 19;
const EINVAL: i32 = 22;
const EIO: i32 = 5;

pub struct Screen {
    framebuffer: AtomicUsize,
    registers: AtomicUsize,
    busy: AtomicBool,
    capabilities: Capabilities,
    framebuffer_address: usize,
    bar_address: usize,
}

impl Screen {
    pub const fn new(width: u32, height: u32, bits: u32, framebuffer_address: usize, bar_address: usize) -> Self {
        Self {
            framebuffer: AtomicUsize::new(0),
            registers: AtomicUsize::new(0),
            busy: AtomicBool::new(false),
            capabilities: Capabilities {
                width,
                height,
                format: if bits == 16 {
                    PixelFormat::Rgb565
                } else {
                    PixelFormat::Xrgb8888
                },
            },
            framebuffer_address,
            bar_address,
        }
    }

    fn vbe_write(&self, register: usize, value: u16) {
        let address = self.registers.load(Ordering::Relaxed) + VBE + 2 * register;
        // SAFETY: the device's register region, placed by `start`, which only stores it once it's there.
        unsafe { (address as *mut u16).write_volatile(value) }
    }

    fn vbe_read(&self, register: usize) -> u16 {
        let address = self.registers.load(Ordering::Relaxed) + VBE + 2 * register;
        // SAFETY: as in `vbe_write`.
        unsafe { (address as *const u16).read_volatile() }
    }

    /// Places a memory region where the devicetree says, and returns its size.
    fn place(bdf: hermes_kcore::pcie::Bdf, index: u8, address: usize) -> Result<u64, i32> {
        let bar = pcie::bar(bdf, index).map_err(|_| -EIO)?.ok_or(-ENODEV)?;
        let register = 0x10 + 4 * u16::from(index);
        match bar.kind {
            BarKind::Io => return Err(-ENODEV),
            BarKind::Memory32 { .. } => Ecam.write32(bdf, register, address as u32),
            BarKind::Memory64 { .. } => {
                Ecam.write32(bdf, register, address as u32);
                Ecam.write32(bdf, register + 4, (address as u64 >> 32) as u32);
            }
        }
        Ok(bar.size)
    }

    /// Finds the device, places its regions, and sets the mode.
    pub fn start(&self) -> Result<(), i32> {
        let function = pcie::find(VENDOR, DEVICE, 0).ok_or(-ENODEV)?;
        let bdf = function.bdf;
        Self::place(bdf, REGISTERS_BAR, self.bar_address)?;
        let size = Self::place(bdf, FRAMEBUFFER_BAR, self.framebuffer_address)?;
        let caps = self.capabilities;
        let bytes = u64::from(caps.width) * u64::from(caps.height) * caps.format.bytes_per_pixel() as u64;
        if bytes > size || !(self.framebuffer_address as u64).is_multiple_of(size) {
            return Err(-EINVAL);
        }
        pcie::enable(bdf, COMMAND_MEMORY);
        self.registers.store(self.bar_address, Ordering::Relaxed);
        if !VBE_IDS.contains(&self.vbe_read(VBE_ID)) {
            return Err(-ENODEV);
        }
        let bits = (caps.format.bytes_per_pixel() * 8) as u16;
        self.vbe_write(VBE_ENABLE, 0);
        self.vbe_write(VBE_XRES, caps.width as u16);
        self.vbe_write(VBE_YRES, caps.height as u16);
        self.vbe_write(VBE_BPP, bits);
        self.vbe_write(VBE_ENABLE, VBE_ENABLED | VBE_LINEAR_FRAMEBUFFER);
        self.vbe_write(VBE_VIRT_WIDTH, caps.width as u16);
        self.vbe_write(VBE_X_OFFSET, 0);
        self.vbe_write(VBE_Y_OFFSET, 0);
        // It says what it took, which is less if it couldn't do what was asked.
        if self.vbe_read(VBE_XRES) != caps.width as u16 || self.vbe_read(VBE_BPP) != bits {
            return Err(-EINVAL);
        }
        self.framebuffer.store(self.framebuffer_address, Ordering::Release);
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
        let base = self.framebuffer.load(Ordering::Acquire);
        if base == 0 {
            return Err(DisplayError::Device);
        }
        if self.busy.swap(true, Ordering::Acquire) {
            return Err(DisplayError::Busy);
        }
        let per_pixel = caps.format.bytes_per_pixel();
        for row in 0..rect.height as usize {
            let from = &pixels[row * pitch as usize * per_pixel..][..rect.width as usize * per_pixel];
            let line = base + ((rect.y as usize + row) * caps.width as usize + rect.x as usize) * per_pixel;
            match caps.format {
                PixelFormat::Rgb565 => {
                    for (column, pixel) in from.as_chunks::<2>().0.iter().enumerate() {
                        let value = u16::from_le_bytes(*pixel);
                        // SAFETY: inside the framebuffer, as `check` held the rectangle to the screen, which `start`
                        // found fits in video memory; and aligned, as the framebuffer is.
                        unsafe { ((line + 2 * column) as *mut u16).write_volatile(value.to_le()) }
                    }
                }
                PixelFormat::Xrgb8888 => {
                    for (column, pixel) in from.as_chunks::<4>().0.iter().enumerate() {
                        let value = u32::from_le_bytes(*pixel);
                        // SAFETY: as above.
                        unsafe { ((line + 4 * column) as *mut u32).write_volatile(value.to_le()) }
                    }
                }
            }
        }
        self.busy.store(false, Ordering::Release);
        Ok(())
    }

    /// Not something this device has, without turning its mode off, which QEMU then shows as no screen at all.
    fn set_blanking(&self, _blank: bool) -> Result<(), DisplayError> {
        Err(DisplayError::NotSupported)
    }
}

macro_rules! define_bochs {
    ($node:ident) => {
        pub mod $node {
            use super::*;
            use hermes_dt::nodes::$node as node;
            use hermes_kcore::device::Device;

            pub static SCREEN: Screen = Screen::new(
                node::WIDTH,
                node::HEIGHT,
                node::BITS_PER_PIXEL,
                node::FRAMEBUFFER_ADDRESS as usize,
                node::BAR_ADDRESS as usize,
            );
            static API: DisplayRef = &SCREEN;

            fn init(_device: &'static Device) -> Result<(), i32> {
                SCREEN.start()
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

hermes_dt::dt_foreach_okay_qemu_bochs_display!(define_bochs);
