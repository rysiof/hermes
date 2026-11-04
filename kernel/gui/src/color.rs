//! Colours, and how much of one covers what's under it.

/// Opacity: 0 is none of it, 255 all of it.
pub type Opa = u8;
pub const OPA_TRANSP: Opa = 0;
pub const OPA_COVER: Opa = 255;

/// A colour in 8 bits a channel. What a buffer holds may have fewer: see `ColorFormat`.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

/// `a * b / 255`, rounded to nearest, exactly, for any two bytes.
pub const fn mul_div_255(a: u32, b: u32) -> u32 {
    let x = a * b + 128;
    (x + (x >> 8)) >> 8
}

impl Color {
    pub const BLACK: Color = Color::hex(0x000000);
    pub const WHITE: Color = Color::hex(0xffffff);

    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }

    /// From `0xRRGGBB`.
    pub const fn hex(value: u32) -> Self {
        Self {
            r: (value >> 16) as u8,
            g: (value >> 8) as u8,
            b: value as u8,
        }
    }

    /// This over `under`, with `opa` of this showing.
    pub const fn mix(self, under: Color, opa: Opa) -> Color {
        const fn channel(over: u8, under: u8, opa: u8) -> u8 {
            (mul_div_255(over as u32, opa as u32) + mul_div_255(under as u32, 255 - opa as u32)) as u8
        }
        Color {
            r: channel(self.r, under.r, opa),
            g: channel(self.g, under.g, opa),
            b: channel(self.b, under.b, opa),
        }
    }

    /// How bright, by ITU-R BT.601's weights, in integers.
    pub const fn luma(self) -> u8 {
        ((self.r as u32 * 299 + self.g as u32 * 587 + self.b as u32 * 114 + 500) / 1000) as u8
    }

    /// As five, six and five bits, red highest.
    pub const fn to_rgb565(self) -> u16 {
        (self.r as u16 >> 3) << 11 | (self.g as u16 >> 2) << 5 | self.b as u16 >> 3
    }

    /// Back to eight bits a channel, by repeating the top bits in the bottom ones, as pixman and so QEMU's displays do.
    pub const fn from_rgb565(value: u16) -> Color {
        let r = (value >> 11) as u8 & 0x1f;
        let g = (value >> 5) as u8 & 0x3f;
        let b = value as u8 & 0x1f;
        Color {
            r: r << 3 | r >> 2,
            g: g << 2 | g >> 4,
            b: b << 3 | b >> 2,
        }
    }

    /// Lighter towards white, or darker towards black for a negative amount, out of 255.
    pub const fn lighten(self, amount: i16) -> Color {
        if amount >= 0 {
            Color::WHITE.mix(self, amount as u8)
        } else {
            Color::BLACK.mix(self, (-amount) as u8)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mul_div_255_is_exact_for_every_pair() {
        for a in 0..=255u32 {
            for b in 0..=255u32 {
                assert_eq!(mul_div_255(a, b), (a * b + 127) / 255, "{a} {b}");
            }
        }
    }

    #[test]
    fn mixing_at_the_ends_is_one_or_the_other() {
        let red = Color::hex(0xff0000);
        let blue = Color::hex(0x0000ff);
        assert_eq!(red.mix(blue, OPA_COVER), red);
        assert_eq!(red.mix(blue, OPA_TRANSP), blue);
        assert_eq!(Color::WHITE.mix(Color::BLACK, 128), Color::rgb(128, 128, 128));
    }

    #[test]
    fn rgb565_round_trips_what_it_can_hold_and_pixman_agrees() {
        for value in 0..=u16::MAX {
            assert_eq!(Color::from_rgb565(value).to_rgb565(), value);
        }
        assert_eq!(Color::from_rgb565(0xffff), Color::WHITE);
        assert_eq!(Color::from_rgb565(0x8410), Color::rgb(0x84, 0x82, 0x84));
    }
}
