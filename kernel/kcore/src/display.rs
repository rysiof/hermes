//! Displays, as Zephyr's class has them: rectangles of pixels go in, at a place, in a format.

/// Why a display request failed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DisplayError {
    /// A rectangle that's not on the display, or a buffer that doesn't have what it says.
    OutOfBounds,
    NotSupported,
    Busy,
    /// The device refused, or stopped answering.
    Device,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PixelFormat {
    /// Four bytes to a pixel, blue first in memory, with the fourth unused.
    Xrgb8888,
    /// Two bytes to a pixel, little-endian, red in the top five bits, then six of green and five of blue.
    Rgb565,
}

impl PixelFormat {
    pub const fn bytes_per_pixel(self) -> usize {
        match self {
            PixelFormat::Xrgb8888 => 4,
            PixelFormat::Rgb565 => 2,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Capabilities {
    pub width: u32,
    pub height: u32,
    pub format: PixelFormat,
}

/// Where in a display, and how a buffer holds it: `pitch` pixels from one row to the next.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// A display. A device of this class has `&'static dyn Display` as its `api`.
pub trait Display: Sync {
    fn capabilities(&self) -> Capabilities;
    /// Pixels in this format, `pitch` to a row of the buffer, on to the display and then shown.
    fn write(&self, rect: Rect, pitch: u32, pixels: &[u8]) -> Result<(), DisplayError>;
    /// Stops showing anything, or starts again.
    fn set_blanking(&self, blank: bool) -> Result<(), DisplayError>;
}

/// Whether this is on a display of that size, and in a buffer that's as long as it says, and how long that is.
pub fn check(capabilities: &Capabilities, rect: &Rect, pitch: u32, length: usize) -> Result<(), DisplayError> {
    let wide_enough = rect
        .x
        .checked_add(rect.width)
        .is_some_and(|end| end <= capabilities.width);
    let high_enough = rect
        .y
        .checked_add(rect.height)
        .is_some_and(|end| end <= capabilities.height);
    if !wide_enough || !high_enough || rect.width == 0 || rect.height == 0 || pitch < rect.width {
        return Err(DisplayError::OutOfBounds);
    }
    let per_pixel = capabilities.format.bytes_per_pixel();
    let needed = (usize::try_from(rect.height - 1).map_err(|_| DisplayError::OutOfBounds)?)
        .checked_mul(pitch as usize)
        .and_then(|rows| rows.checked_add(rect.width as usize))
        .and_then(|pixels| pixels.checked_mul(per_pixel))
        .ok_or(DisplayError::OutOfBounds)?;
    if length < needed {
        return Err(DisplayError::OutOfBounds);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const CAPABILITIES: Capabilities = Capabilities {
        width: 64,
        height: 32,
        format: PixelFormat::Xrgb8888,
    };

    fn rect(x: u32, y: u32, width: u32, height: u32) -> Rect {
        Rect { x, y, width, height }
    }

    #[test]
    fn what_is_on_it_is_allowed_and_what_is_not_is_not() {
        assert_eq!(check(&CAPABILITIES, &rect(0, 0, 64, 32), 64, 64 * 32 * 4), Ok(()));
        assert_eq!(
            check(&CAPABILITIES, &rect(60, 0, 5, 1), 5, 20),
            Err(DisplayError::OutOfBounds)
        );
        assert_eq!(
            check(&CAPABILITIES, &rect(0, 31, 1, 2), 1, 8),
            Err(DisplayError::OutOfBounds)
        );
        assert_eq!(
            check(&CAPABILITIES, &rect(u32::MAX, 0, 2, 1), 2, 8),
            Err(DisplayError::OutOfBounds)
        );
        assert_eq!(
            check(&CAPABILITIES, &rect(0, 0, 0, 1), 1, 8),
            Err(DisplayError::OutOfBounds)
        );
    }

    #[test]
    fn rgb565_takes_two_bytes_a_pixel() {
        let capabilities = Capabilities {
            format: PixelFormat::Rgb565,
            ..CAPABILITIES
        };
        assert_eq!(check(&capabilities, &rect(0, 0, 2, 2), 2, 8), Ok(()));
        assert_eq!(
            check(&capabilities, &rect(0, 0, 2, 2), 2, 7),
            Err(DisplayError::OutOfBounds)
        );
    }

    #[test]
    fn a_buffer_has_to_have_what_it_says() {
        assert_eq!(
            check(&CAPABILITIES, &rect(0, 0, 2, 2), 2, 15),
            Err(DisplayError::OutOfBounds)
        );
        // Its last row needs only as much as the rectangle, and not the whole pitch.
        assert_eq!(check(&CAPABILITIES, &rect(0, 0, 2, 2), 4, 6 * 4), Ok(()));
        assert_eq!(
            check(&CAPABILITIES, &rect(0, 0, 2, 2), 4, 6 * 4 - 1),
            Err(DisplayError::OutOfBounds)
        );
        assert_eq!(
            check(&CAPABILITIES, &rect(0, 0, 2, 1), 1, 8),
            Err(DisplayError::OutOfBounds)
        );
    }
}
