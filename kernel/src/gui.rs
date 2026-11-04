//! A GUI on a display, as LVGL is on Zephyr's: the `hermes_gui` library, which is all of it but this, put on a
//! display by its devicetree label, given input devices' events, and stepped by the kernel's clock.
//!
//! ```ignore
//! let display = gui::Display::get("display0").unwrap();
//! let (width, height) = display.size();
//! let mut screen: Screen<16> = Screen::new(width, height, Theme::DARK);
//! let mut tablet = gui::Indev::get("input0", Calibration::qemu(width, height)).unwrap();
//! loop {
//!     tablet.poll(|input| screen.input(input));
//!     while let Some((id, event)) = screen.next_event() { /* ... */ }
//!     gui::refresh(&display, &mut screen)?;      // animations to now, and what's dirty drawn
//!     hermes::thread::sleep(10);
//! }
//! ```
//!
//! What's dirty is drawn through one buffer of `CONFIG_GUI_BUFFER_SIZE` bytes, a strip of rows at a time, each written
//! to the display as it's done: no framebuffer in RAM.

pub use hermes_gui::*;

use crate::display::{DisplayError, PixelFormat};
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, Ordering};
#[cfg(not(target_has_atomic = "ptr"))]
use hermes_arch_api::atomic::*;
use hermes_drivers::display::DisplayRef;

const BUFFER_SIZE: usize = hermes_config::GUI_BUFFER_SIZE as usize;

/// The buffer drawing goes through, and whether somebody's drawing in it.
struct Buffer {
    bytes: UnsafeCell<[u8; BUFFER_SIZE]>,
    taken: AtomicBool,
}

// SAFETY: `bytes` is only reached by whoever set `taken`, until they clear it.
unsafe impl Sync for Buffer {}

static BUFFER: Buffer = Buffer {
    bytes: UnsafeCell::new([0; BUFFER_SIZE]),
    taken: AtomicBool::new(false),
};

/// A display the GUI can draw on: one whose format it has.
#[derive(Clone, Copy)]
pub struct Display {
    display: DisplayRef,
    format: ColorFormat,
}

impl Display {
    /// What's labelled this in the devicetree, if it's started.
    pub fn get(name: &str) -> Option<Self> {
        Self::new(crate::display::get(name)?)
    }

    pub fn new(display: DisplayRef) -> Option<Self> {
        let format = match display.capabilities().format {
            PixelFormat::Rgb565 => ColorFormat::Rgb565,
            PixelFormat::Xrgb8888 => ColorFormat::Xrgb8888,
        };
        Some(Self { display, format })
    }

    pub fn size(&self) -> (i32, i32) {
        let capabilities = self.display.capabilities();
        (capabilities.width as i32, capabilities.height as i32)
    }

    pub fn format(&self) -> ColorFormat {
        self.format
    }

    /// Draws what's dirty, and gives how many strips that took. A screen bigger than the display is cut off.
    pub fn draw<const N: usize>(&self, screen: &mut Screen<N>) -> Result<u32, DisplayError> {
        if BUFFER.taken.swap(true, Ordering::Acquire) {
            return Err(DisplayError::Busy);
        }
        // SAFETY: taken, above, until it's given back below.
        let bytes = unsafe { &mut *BUFFER.bytes.get() };
        let (width, height) = self.size();
        let mut result = Ok(());
        let drawn = screen.render(self.format, bytes, |area, pixels| {
            let area = area.intersect(&Rect::new(0, 0, width, height));
            if area.is_empty() || result.is_err() {
                return;
            }
            let rect = crate::display::Rect {
                x: area.x as u32,
                y: area.y as u32,
                width: area.w as u32,
                height: area.h as u32,
            };
            result = self.display.write(rect, area.w as u32, pixels);
        });
        BUFFER.taken.store(false, Ordering::Release);
        result?;
        drawn.map_err(|_| DisplayError::OutOfBounds)
    }
}

/// Steps the screen's animations to the kernel's clock, then draws what's dirty on the display.
pub fn refresh<const N: usize>(display: &Display, screen: &mut Screen<N>) -> Result<u32, DisplayError> {
    screen.tick(crate::time::uptime_millis());
    display.draw(screen)
}

/// An input device, as the GUI's pointer or keys: a tablet, mouse, touchscreen or keyboard.
#[cfg(CONFIG_INPUT)]
pub struct Indev {
    device: hermes_drivers::input::InputRef,
    decoder: Decoder,
}

#[cfg(CONFIG_INPUT)]
impl Indev {
    /// What's labelled this in the devicetree, if it's started, with its axes spread over the screen as `calibration`
    /// says.
    pub fn get(name: &str, calibration: Calibration) -> Option<Self> {
        Some(Self {
            device: crate::input::get(name)?,
            decoder: Decoder::new(calibration),
        })
    }

    /// Gives `to` all that's waiting, as the GUI's input. Returns how many events there were.
    pub fn poll(&mut self, mut to: impl FnMut(Input)) -> usize {
        let mut count = 0;
        while let Ok(Some(event)) = self.device.next_event() {
            count += 1;
            if let Some(input) = self.decoder.event(event.kind, event.code, event.value) {
                to(input);
            }
        }
        count
    }
}
