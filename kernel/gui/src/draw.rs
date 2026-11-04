//! What's drawn: rectangles with rounded corners and borders, lines, text and images, all anti-aliased, and all in
//! integers, so that every target draws the same pixels and a golden image holds on all of them.
//!
//! Edges are anti-aliased by coverage: a pixel on an edge is sampled at 4 by 4 points, in eighths of a pixel, and
//! blended by how many are inside. Inside and outside an edge, pixels are filled or left without sampling.

use crate::buf::DrawBuf;
use crate::color::{Color, Opa, mul_div_255};
use crate::font::Font;
use crate::geom::{Point, Rect};

/// Samples a pixel has, each way.
const SAMPLES: i32 = 4;
/// What a pixel is, in the units samples are placed in.
const SUB: i64 = 8;

/// How much of a pixel `inside` says is in, out of 16.
fn coverage(px: i32, py: i32, inside: impl Fn(i64, i64) -> bool) -> u32 {
    let mut count = 0;
    for j in 0..SAMPLES {
        let sy = i64::from(py) * SUB + i64::from(2 * j + 1);
        for i in 0..SAMPLES {
            let sx = i64::from(px) * SUB + i64::from(2 * i + 1);
            count += u32::from(inside(sx, sy));
        }
    }
    count
}

/// Coverage out of 16 as an opacity, scaled by `opa`.
fn scaled(count: u32, opa: Opa) -> Opa {
    mul_div_255(count * 255 / 16, u32::from(opa)) as Opa
}

/// A rectangle with rounded corners, in sample units.
#[derive(Clone, Copy)]
struct Rounded {
    x1: i64,
    y1: i64,
    x2: i64,
    y2: i64,
    r: i64,
}

impl Rounded {
    fn new(rect: Rect, radius: i32) -> Self {
        let radius = radius.clamp(0, rect.w.min(rect.h) / 2);
        Rounded {
            x1: i64::from(rect.x) * SUB,
            y1: i64::from(rect.y) * SUB,
            x2: i64::from(rect.right()) * SUB,
            y2: i64::from(rect.bottom()) * SUB,
            r: i64::from(radius) * SUB,
        }
    }

    /// Whether a sample is inside: within the radius of the rectangle that's the radius in from each side.
    fn inside(&self, sx: i64, sy: i64) -> bool {
        if sx < self.x1 || sx >= self.x2 || sy < self.y1 || sy >= self.y2 {
            return false;
        }
        let cx = sx.clamp(self.x1 + self.r, self.x2 - self.r);
        let cy = sy.clamp(self.y1 + self.r, self.y2 - self.r);
        let (dx, dy) = (sx - cx, sy - cy);
        dx * dx + dy * dy <= self.r * self.r
    }
}

/// How a rectangle looks.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct RectDsc {
    pub radius: i32,
    pub bg_color: Color,
    pub bg_opa: Opa,
    pub border_color: Color,
    pub border_width: i32,
    pub border_opa: Opa,
}

impl Default for RectDsc {
    fn default() -> Self {
        Self {
            radius: 0,
            bg_color: Color::WHITE,
            bg_opa: 255,
            border_color: Color::BLACK,
            border_width: 0,
            border_opa: 255,
        }
    }
}

/// A filled rectangle with rounded corners: the rows and columns more than the radius from an edge are filled
/// whole, and only the corners are sampled.
pub fn fill_rounded(buf: &mut DrawBuf, rect: Rect, radius: i32, color: Color, opa: Opa) {
    let shape = Rounded::new(rect, radius);
    let r = (shape.r / SUB) as i32;
    if r == 0 {
        buf.fill(rect, color, opa);
        return;
    }
    // The middle band, top to bottom, and the bands beside the corners.
    buf.fill(Rect::new(rect.x + r, rect.y, rect.w - 2 * r, rect.h), color, opa);
    buf.fill(Rect::new(rect.x, rect.y + r, r, rect.h - 2 * r), color, opa);
    buf.fill(Rect::new(rect.right() - r, rect.y + r, r, rect.h - 2 * r), color, opa);
    for corner in [
        Rect::new(rect.x, rect.y, r, r),
        Rect::new(rect.right() - r, rect.y, r, r),
        Rect::new(rect.x, rect.bottom() - r, r, r),
        Rect::new(rect.right() - r, rect.bottom() - r, r, r),
    ] {
        let corner = corner.intersect(&buf.clip());
        for y in corner.y..corner.bottom() {
            for x in corner.x..corner.right() {
                let count = coverage(x, y, |sx, sy| shape.inside(sx, sy));
                buf.blend(x, y, color, scaled(count, opa));
            }
        }
    }
}

/// A border `width` wide just inside `rect`: what's inside the outer edge and not the inner one.
pub fn border(buf: &mut DrawBuf, rect: Rect, radius: i32, width: i32, color: Color, opa: Opa) {
    if width <= 0 || rect.is_empty() {
        return;
    }
    let outer = Rounded::new(rect, radius);
    let inner_rect = rect.inset(width);
    if inner_rect.is_empty() {
        fill_rounded(buf, rect, radius, color, opa);
        return;
    }
    let r = (outer.r / SUB) as i32;
    let inner = Rounded::new(inner_rect, r - width);
    // Rows and columns that only straight edges cross are filled without sampling.
    let straight = Rect::new(rect.x + r.max(width), rect.y + r.max(width), 0, 0);
    let (straight_x2, straight_y2) = (rect.right() - r.max(width), rect.bottom() - r.max(width));
    if r == 0 {
        buf.fill(Rect::new(rect.x, rect.y, rect.w, width), color, opa);
        buf.fill(Rect::new(rect.x, rect.bottom() - width, rect.w, width), color, opa);
        buf.fill(Rect::new(rect.x, rect.y + width, width, rect.h - 2 * width), color, opa);
        buf.fill(
            Rect::new(rect.right() - width, rect.y + width, width, rect.h - 2 * width),
            color,
            opa,
        );
        return;
    }
    buf.fill(
        Rect::from_corners(straight.x, rect.y, straight_x2, rect.y + width),
        color,
        opa,
    );
    buf.fill(
        Rect::from_corners(straight.x, rect.bottom() - width, straight_x2, rect.bottom()),
        color,
        opa,
    );
    buf.fill(
        Rect::from_corners(rect.x, straight.y, rect.x + width, straight_y2),
        color,
        opa,
    );
    buf.fill(
        Rect::from_corners(rect.right() - width, straight.y, rect.right(), straight_y2),
        color,
        opa,
    );
    let side = r.max(width);
    for corner in [
        Rect::new(rect.x, rect.y, side, side),
        Rect::new(rect.right() - side, rect.y, side, side),
        Rect::new(rect.x, rect.bottom() - side, side, side),
        Rect::new(rect.right() - side, rect.bottom() - side, side, side),
    ] {
        let corner = corner.intersect(&buf.clip());
        for y in corner.y..corner.bottom() {
            for x in corner.x..corner.right() {
                let count = coverage(x, y, |sx, sy| outer.inside(sx, sy) && !inner.inside(sx, sy));
                buf.blend(x, y, color, scaled(count, opa));
            }
        }
    }
}

/// A rectangle as `dsc` says: its background, then its border over it.
pub fn rect(buf: &mut DrawBuf, rect: Rect, dsc: &RectDsc) {
    if dsc.bg_opa > 0 {
        fill_rounded(buf, rect, dsc.radius, dsc.bg_color, dsc.bg_opa);
    }
    if dsc.border_width > 0 && dsc.border_opa > 0 {
        border(
            buf,
            rect,
            dsc.radius,
            dsc.border_width,
            dsc.border_color,
            dsc.border_opa,
        );
    }
}

/// A line `width` wide from the middle of one pixel to the middle of another, with round ends.
pub fn line(buf: &mut DrawBuf, from: Point, to: Point, width: i32, color: Color, opa: Opa) {
    if width <= 0 {
        return;
    }
    let half = i64::from(width) * SUB / 2;
    let (ax, ay) = (i64::from(from.x) * SUB + SUB / 2, i64::from(from.y) * SUB + SUB / 2);
    let (bx, by) = (i64::from(to.x) * SUB + SUB / 2, i64::from(to.y) * SUB + SUB / 2);
    let (dx, dy) = (bx - ax, by - ay);
    let length2 = dx * dx + dy * dy;
    // Whether a sample is within half the width of the segment.
    let near = |sx: i64, sy: i64| {
        let (px, py) = (sx - ax, sy - ay);
        let along = px * dx + py * dy;
        if along <= 0 || length2 == 0 {
            px * px + py * py <= half * half
        } else if along >= length2 {
            let (qx, qy) = (sx - bx, sy - by);
            qx * qx + qy * qy <= half * half
        } else {
            let across = px * dy - py * dx;
            // The distance squared is across² / length², without dividing. It's i128, as a long line's would overflow.
            i128::from(across) * i128::from(across) <= i128::from(half * half) * i128::from(length2)
        }
    };
    let reach = width / 2 + 1;
    let bounds = Rect::from_corners(
        from.x.min(to.x) - reach,
        from.y.min(to.y) - reach,
        from.x.max(to.x) + reach + 1,
        from.y.max(to.y) + reach + 1,
    )
    .intersect(&buf.clip());
    for y in bounds.y..bounds.bottom() {
        for x in bounds.x..bounds.right() {
            let count = coverage(x, y, near);
            if count > 0 {
                buf.blend(x, y, color, scaled(count, opa));
            }
        }
    }
}

/// Text on one line, its top left at `at`. Gives back where the pen ended.
pub fn text(buf: &mut DrawBuf, at: Point, text: &str, font: &Font, color: Color, opa: Opa) -> i32 {
    let mut pen = at.x;
    let clip = buf.clip();
    for ch in text.chars() {
        let Some(glyph) = font.glyph(ch) else { continue };
        let gx = pen + i32::from(glyph.left);
        let gy = at.y + i32::from(glyph.top);
        let area = Rect::new(gx, gy, i32::from(glyph.width), i32::from(glyph.height)).intersect(&clip);
        for y in area.y..area.bottom() {
            for x in area.x..area.right() {
                let level = font.coverage(glyph, (x - gx) as u32, (y - gy) as u32);
                if level > 0 {
                    buf.blend(x, y, color, mul_div_255(u32::from(level) * 17, u32::from(opa)) as Opa);
                }
            }
        }
        pen += i32::from(glyph.advance);
    }
    pen
}

/// How an image holds its pixels.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ImageFormat {
    /// As `ColorFormat::Rgb565`, opaque.
    Rgb565,
    /// Four bytes, blue first, then green, red and alpha.
    Argb8888,
    /// One byte of opacity, for a colour given when it's drawn: icons.
    A8,
}

/// A picture, as a C array in flash would hold it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Image {
    pub width: u16,
    pub height: u16,
    pub format: ImageFormat,
    pub data: &'static [u8],
}

/// An image with its top left at `at`. `recolor` is what an `A8` image is drawn in.
pub fn image(buf: &mut DrawBuf, at: Point, image: &Image, recolor: Color, opa: Opa) {
    let area = Rect::new(at.x, at.y, i32::from(image.width), i32::from(image.height)).intersect(&buf.clip());
    for y in area.y..area.bottom() {
        for x in area.x..area.right() {
            let index = (y - at.y) as usize * usize::from(image.width) + (x - at.x) as usize;
            let (color, alpha) = match image.format {
                ImageFormat::Rgb565 => {
                    let at = index * 2;
                    (
                        Color::from_rgb565(u16::from_le_bytes([image.data[at], image.data[at + 1]])),
                        255,
                    )
                }
                ImageFormat::Argb8888 => {
                    let p = &image.data[index * 4..index * 4 + 4];
                    (Color::rgb(p[2], p[1], p[0]), p[3])
                }
                ImageFormat::A8 => (recolor, image.data[index]),
            };
            buf.blend(x, y, color, mul_div_255(u32::from(alpha), u32::from(opa)) as Opa);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::buf::ColorFormat;
    use crate::fonts::SANS_14;

    fn canvas(data: &mut [u8], w: i32, h: i32) -> DrawBuf<'_> {
        let mut buf = DrawBuf::new(data, ColorFormat::Xrgb8888, Rect::new(0, 0, w, h)).unwrap();
        buf.fill(Rect::new(0, 0, w, h), Color::BLACK, 255);
        buf
    }

    fn lit(buf: &DrawBuf) -> usize {
        let area = buf.area();
        let mut count = 0;
        for y in area.y..area.bottom() {
            for x in area.x..area.right() {
                count += usize::from(buf.get(x, y) != Color::BLACK);
            }
        }
        count
    }

    #[test]
    fn a_square_cornered_rectangle_is_exactly_its_pixels() {
        let mut data = [0u8; 20 * 20 * 4];
        let mut buf = canvas(&mut data, 20, 20);
        fill_rounded(&mut buf, Rect::new(2, 3, 5, 4), 0, Color::WHITE, 255);
        assert_eq!(lit(&buf), 20);
        assert_eq!(buf.get(2, 3), Color::WHITE);
        assert_eq!(buf.get(6, 6), Color::WHITE);
        assert_eq!(buf.get(7, 6), Color::BLACK);
    }

    #[test]
    fn rounded_corners_are_cut_and_soft() {
        let mut data = [0u8; 20 * 20 * 4];
        let mut buf = canvas(&mut data, 20, 20);
        fill_rounded(&mut buf, Rect::new(0, 0, 20, 20), 8, Color::WHITE, 255);
        // The corner pixel is outside the circle, the middle of an edge is in, and between them it's grey.
        assert_eq!(buf.get(0, 0), Color::BLACK);
        assert_eq!(buf.get(10, 0), Color::WHITE);
        assert_eq!(buf.get(0, 10), Color::WHITE);
        let grey = buf.get(2, 2);
        assert!(grey != Color::BLACK && grey != Color::WHITE, "{grey:?}");
        // Symmetric each way.
        for y in 0..20 {
            for x in 0..20 {
                assert_eq!(buf.get(x, y), buf.get(19 - x, y));
                assert_eq!(buf.get(x, y), buf.get(x, 19 - y));
            }
        }
    }

    #[test]
    fn a_border_leaves_the_middle_alone() {
        let mut data = [0u8; 20 * 20 * 4];
        let mut buf = canvas(&mut data, 20, 20);
        border(&mut buf, Rect::new(0, 0, 20, 20), 0, 2, Color::WHITE, 255);
        assert_eq!(lit(&buf), 400 - 16 * 16);
        let mut data = [0u8; 20 * 20 * 4];
        let mut buf = canvas(&mut data, 20, 20);
        border(&mut buf, Rect::new(0, 0, 20, 20), 6, 2, Color::WHITE, 255);
        assert_eq!(buf.get(10, 10), Color::BLACK);
        assert_eq!(buf.get(10, 0), Color::WHITE);
        assert_eq!(buf.get(10, 2), Color::BLACK);
        assert_eq!(buf.get(0, 0), Color::BLACK);
    }

    #[test]
    fn a_line_covers_the_pixels_it_goes_through() {
        let mut data = [0u8; 20 * 20 * 4];
        let mut buf = canvas(&mut data, 20, 20);
        line(&mut buf, Point::new(2, 5), Point::new(17, 5), 1, Color::WHITE, 255);
        for x in 3..=16 {
            assert_eq!(buf.get(x, 5), Color::WHITE, "{x}");
            assert_eq!(buf.get(x, 3), Color::BLACK);
        }
        // Its ends are round, so the end pixels' corners aren't covered.
        for x in [2, 17] {
            let end = buf.get(x, 5);
            assert!(end != Color::BLACK && end != Color::WHITE, "{end:?}");
        }
        assert_eq!(buf.get(1, 5), Color::BLACK);
        assert_eq!(buf.get(18, 5), Color::BLACK);
        let mut data = [0u8; 20 * 20 * 4];
        let mut buf = canvas(&mut data, 20, 20);
        line(&mut buf, Point::new(0, 0), Point::new(19, 19), 2, Color::WHITE, 255);
        for i in 0..20 {
            assert_eq!(buf.get(i, i), Color::WHITE);
        }
        assert_eq!(buf.get(19, 0), Color::BLACK);
    }

    #[test]
    fn text_is_drawn_where_it_says_and_advances_the_pen() {
        let mut data = [0u8; 60 * 20 * 4];
        let mut buf = canvas(&mut data, 60, 20);
        let end = text(&mut buf, Point::new(1, 1), "Hi", &SANS_14, Color::WHITE, 255);
        assert_eq!(end, 1 + SANS_14.width("Hi"));
        assert!(lit(&buf) > 20);
        // Nothing above the line's top or beyond where the pen ended.
        for x in 0..60 {
            assert_eq!(buf.get(x, 0), Color::BLACK);
        }
        for y in 0..20 {
            for x in end + 1..60 {
                assert_eq!(buf.get(x, y), Color::BLACK);
            }
        }
    }

    #[test]
    fn an_image_blends_by_its_alpha() {
        static PIXELS: [u8; 8] = [0, 0, 255, 255, 0, 0, 255, 0];
        let red = Image {
            width: 2,
            height: 1,
            format: ImageFormat::Argb8888,
            data: &PIXELS,
        };
        let mut data = [0u8; 4 * 4 * 4];
        let mut buf = canvas(&mut data, 4, 4);
        image(&mut buf, Point::new(1, 1), &red, Color::WHITE, 255);
        assert_eq!(buf.get(1, 1), Color::hex(0xff0000));
        assert_eq!(buf.get(2, 1), Color::BLACK);
        static MASK: [u8; 1] = [128];
        let icon = Image {
            width: 1,
            height: 1,
            format: ImageFormat::A8,
            data: &MASK,
        };
        image(&mut buf, Point::new(0, 0), &icon, Color::WHITE, 255);
        assert_eq!(buf.get(0, 0), Color::rgb(128, 128, 128));
    }
}
