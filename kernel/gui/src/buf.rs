//! Framebuffers: some rows of the screen, or all of it, in a display's own format, and the clipping everything drawn
//! into one goes through.
//!
//! A `DrawBuf` is a window onto the screen: `area` says which part its bytes are, and nothing outside `clip`, which is
//! always inside `area`, is ever written. That one check is what lets a screen be drawn a strip at a time into a buffer
//! much smaller than it, and what keeps a widget inside its parent.

use crate::color::{Color, Opa};
use crate::geom::Rect;

/// How a buffer holds a pixel.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ColorFormat {
    /// Two bytes, little-endian: red in the top five bits, then six of green and five of blue.
    Rgb565,
    /// Four bytes, blue first in memory, with alpha in the fourth, which is always opaque here.
    Argb8888,
    /// As `Argb8888`, with the fourth byte unused and zero, as virtio's GPU and Hermes' displays have it.
    Xrgb8888,
    /// A bit, 1 for white, eight to a byte with the leftmost in the top bit, and each row starting on a byte, as
    /// Zephyr's `PIXEL_FORMAT_MONO01` with a horizontal layout. A colour is white if it's at least half bright.
    Mono,
}

impl ColorFormat {
    /// How many bytes a row of this many pixels takes.
    pub const fn row_bytes(self, width: usize) -> usize {
        match self {
            ColorFormat::Rgb565 => width * 2,
            ColorFormat::Argb8888 | ColorFormat::Xrgb8888 => width * 4,
            ColorFormat::Mono => width.div_ceil(8),
        }
    }

    /// How many rows of this width fit in this many bytes.
    pub const fn rows_in(self, width: usize, bytes: usize) -> usize {
        match bytes.checked_div(self.row_bytes(width)) {
            Some(rows) => rows,
            None => 0,
        }
    }
}

/// Pixels for part of the screen.
pub struct DrawBuf<'a> {
    data: &'a mut [u8],
    format: ColorFormat,
    area: Rect,
    /// Bytes from one row to the next.
    stride: usize,
    clip: Rect,
}

/// Why a buffer can't be what it was asked to be.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct TooSmall;

impl<'a> DrawBuf<'a> {
    /// `data` as the pixels of `area`, row after row with nothing between.
    pub fn new(data: &'a mut [u8], format: ColorFormat, area: Rect) -> Result<Self, TooSmall> {
        let area = if area.is_empty() { Rect::EMPTY } else { area };
        let stride = format.row_bytes(area.w.max(0) as usize);
        if data.len() < stride * area.h.max(0) as usize {
            return Err(TooSmall);
        }
        Ok(Self {
            data,
            format,
            area,
            stride,
            clip: area,
        })
    }

    pub fn format(&self) -> ColorFormat {
        self.format
    }

    pub fn area(&self) -> Rect {
        self.area
    }

    /// What drawing may change now.
    pub fn clip(&self) -> Rect {
        self.clip
    }

    /// Narrows what may be drawn to this, and never past the buffer's own area. Gives back what it was, to put back.
    pub fn set_clip(&mut self, clip: Rect) -> Rect {
        let old = self.clip;
        self.clip = clip.intersect(&self.area);
        old
    }

    /// The bytes this has drawn, row after row.
    pub fn bytes(&self) -> &[u8] {
        &self.data[..self.stride * self.area.h.max(0) as usize]
    }

    fn at(&self, x: i32, y: i32) -> usize {
        (y - self.area.y) as usize * self.stride + (x - self.area.x) as usize * self.pixel_bytes()
    }

    const fn pixel_bytes(&self) -> usize {
        match self.format {
            ColorFormat::Rgb565 => 2,
            ColorFormat::Argb8888 | ColorFormat::Xrgb8888 => 4,
            ColorFormat::Mono => 0,
        }
    }

    /// What's at this pixel, which has to be inside the area.
    pub fn get(&self, x: i32, y: i32) -> Color {
        match self.format {
            ColorFormat::Rgb565 => {
                let at = self.at(x, y);
                Color::from_rgb565(u16::from_le_bytes([self.data[at], self.data[at + 1]]))
            }
            ColorFormat::Argb8888 | ColorFormat::Xrgb8888 => {
                let at = self.at(x, y);
                Color::rgb(self.data[at + 2], self.data[at + 1], self.data[at])
            }
            ColorFormat::Mono => {
                let column = (x - self.area.x) as usize;
                let byte = self.data[(y - self.area.y) as usize * self.stride + column / 8];
                if byte & 0x80 >> (column % 8) != 0 {
                    Color::WHITE
                } else {
                    Color::BLACK
                }
            }
        }
    }

    /// Sets this pixel, which has to be inside the area: callers have clipped already.
    fn put(&mut self, x: i32, y: i32, color: Color) {
        match self.format {
            ColorFormat::Rgb565 => {
                let at = self.at(x, y);
                self.data[at..at + 2].copy_from_slice(&color.to_rgb565().to_le_bytes());
            }
            ColorFormat::Argb8888 | ColorFormat::Xrgb8888 => {
                let at = self.at(x, y);
                let alpha = if self.format == ColorFormat::Argb8888 { 0xff } else { 0 };
                self.data[at..at + 4].copy_from_slice(&[color.b, color.g, color.r, alpha]);
            }
            ColorFormat::Mono => {
                let column = (x - self.area.x) as usize;
                let byte = &mut self.data[(y - self.area.y) as usize * self.stride + column / 8];
                let bit = 0x80 >> (column % 8);
                if color.luma() >= 128 {
                    *byte |= bit;
                } else {
                    *byte &= !bit;
                }
            }
        }
    }

    /// `color` over this pixel with `opa` of it showing, if it's inside the clip.
    pub fn blend(&mut self, x: i32, y: i32, color: Color, opa: Opa) {
        if opa == 0 || !self.clip.contains(crate::geom::Point::new(x, y)) {
            return;
        }
        let color = if opa == 255 {
            color
        } else {
            color.mix(self.get(x, y), opa)
        };
        self.put(x, y, color);
    }

    /// `color` over as much of `rect` as is inside the clip.
    pub fn fill(&mut self, rect: Rect, color: Color, opa: Opa) {
        let rect = rect.intersect(&self.clip);
        if rect.is_empty() || opa == 0 {
            return;
        }
        if opa == 255 && self.format != ColorFormat::Mono {
            // A row once, then copied: most of what's drawn is this.
            let bytes = self.pixel_bytes();
            let first = self.at(rect.x, rect.y);
            self.put(rect.x, rect.y, color);
            for column in 1..rect.w as usize {
                self.data.copy_within(first..first + bytes, first + column * bytes);
            }
            let length = rect.w as usize * bytes;
            for row in 1..rect.h as usize {
                let to = first + row * self.stride;
                self.data.copy_within(first..first + length, to);
            }
            return;
        }
        for y in rect.y..rect.bottom() {
            for x in rect.x..rect.right() {
                self.blend(x, y, color, opa);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_are_as_long_as_their_format_needs() {
        assert_eq!(ColorFormat::Rgb565.row_bytes(10), 20);
        assert_eq!(ColorFormat::Xrgb8888.row_bytes(10), 40);
        assert_eq!(ColorFormat::Mono.row_bytes(10), 2);
        assert_eq!(ColorFormat::Rgb565.rows_in(320, 6400), 10);
    }

    #[test]
    fn a_buffer_too_small_for_its_area_is_refused() {
        let mut data = [0u8; 10];
        assert!(DrawBuf::new(&mut data, ColorFormat::Rgb565, Rect::new(0, 0, 5, 1)).is_ok());
        assert_eq!(
            DrawBuf::new(&mut data, ColorFormat::Rgb565, Rect::new(0, 0, 3, 2)).err(),
            Some(TooSmall)
        );
    }

    #[test]
    fn each_format_holds_what_it_is_given() {
        let red = Color::hex(0xff0000);
        for format in [ColorFormat::Rgb565, ColorFormat::Argb8888, ColorFormat::Xrgb8888] {
            let mut data = [0u8; 64];
            let mut buf = DrawBuf::new(&mut data, format, Rect::new(10, 20, 4, 2)).unwrap();
            buf.fill(Rect::new(11, 21, 1, 1), red, 255);
            assert_eq!(buf.get(11, 21), red);
            assert_eq!(buf.get(10, 21), Color::BLACK);
        }
        let mut data = [0u8; 4];
        let mut buf = DrawBuf::new(&mut data, ColorFormat::Mono, Rect::new(0, 0, 10, 2)).unwrap();
        buf.fill(Rect::new(1, 1, 8, 1), Color::hex(0x808080), 255);
        assert_eq!(buf.bytes(), &[0, 0, 0x7f, 0x80]);
        buf.blend(2, 1, Color::BLACK, 255);
        assert_eq!(buf.get(2, 1), Color::BLACK);
    }

    #[test]
    fn xrgb_is_blue_first_and_argb_is_opaque() {
        let mut data = [0u8; 8];
        let mut buf = DrawBuf::new(&mut data, ColorFormat::Argb8888, Rect::new(0, 0, 1, 1)).unwrap();
        buf.fill(Rect::new(0, 0, 1, 1), Color::rgb(1, 2, 3), 255);
        assert_eq!(buf.bytes(), &[3, 2, 1, 0xff]);
        let mut buf = DrawBuf::new(&mut data, ColorFormat::Xrgb8888, Rect::new(0, 0, 1, 1)).unwrap();
        buf.fill(Rect::new(0, 0, 1, 1), Color::rgb(1, 2, 3), 255);
        assert_eq!(buf.bytes(), &[3, 2, 1, 0]);
    }

    #[test]
    fn nothing_is_drawn_outside_the_clip_or_the_area() {
        let mut data = [0u8; 4 * 4 * 2];
        let mut buf = DrawBuf::new(&mut data, ColorFormat::Rgb565, Rect::new(100, 100, 4, 4)).unwrap();
        buf.set_clip(Rect::new(101, 101, 2, 2));
        buf.fill(Rect::new(0, 0, 1000, 1000), Color::WHITE, 255);
        buf.blend(100, 100, Color::WHITE, 255);
        buf.fill(Rect::new(0, 0, 1000, 1000), Color::WHITE, 100);
        let lit: usize = buf.bytes().chunks(2).filter(|p| p != &[0, 0]).count();
        assert_eq!(lit, 4);
        assert_eq!(buf.get(101, 101), Color::WHITE);
        assert_eq!(buf.get(103, 101), Color::BLACK);
        // A clip asked for outside the area is no more than the area.
        buf.set_clip(Rect::new(0, 0, 1000, 1000));
        assert_eq!(buf.clip(), Rect::new(100, 100, 4, 4));
    }
}
