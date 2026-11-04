//! Bitmap fonts, anti-aliased: each glyph's pixels are 4 bits of coverage, two to a byte. The built-in ones are made
//! from DejaVu Sans by `tools/gui_font`; see `fonts`.

/// A character's picture, and where it goes from the pen.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Glyph {
    pub ch: char,
    /// How far the pen moves on after it.
    pub advance: u8,
    /// From the pen to its first column.
    pub left: i8,
    /// From the top of the line to its first row.
    pub top: u8,
    pub width: u8,
    pub height: u8,
    /// Where its first byte is in the font's bitmap.
    pub offset: u32,
}

pub struct Font {
    /// From one line's top to the next's.
    pub line_height: u8,
    /// From a line's top to where letters sit.
    pub baseline: u8,
    /// In order of `ch`.
    pub glyphs: &'static [Glyph],
    pub bitmap: &'static [u8],
}

impl Font {
    /// What's drawn for this character. What the font doesn't have is drawn as `?`, or as nothing if it hasn't that.
    pub fn glyph(&self, ch: char) -> Option<&Glyph> {
        let found = self.glyphs.binary_search_by(|glyph| glyph.ch.cmp(&ch));
        match found {
            Ok(index) => Some(&self.glyphs[index]),
            Err(_) if ch != '?' => self.glyph('?'),
            Err(_) => None,
        }
    }

    /// Coverage of a glyph's pixel, 0 to 15.
    pub fn coverage(&self, glyph: &Glyph, column: u32, row: u32) -> u8 {
        let index = (row * u32::from(glyph.width) + column) as usize;
        let byte = self.bitmap[glyph.offset as usize + index / 2];
        if index.is_multiple_of(2) {
            byte >> 4
        } else {
            byte & 0x0f
        }
    }

    /// How wide this text is, in pixels.
    pub fn width(&self, text: &str) -> i32 {
        text.chars()
            .filter_map(|ch| self.glyph(ch))
            .map(|glyph| i32::from(glyph.advance))
            .sum()
    }
}

#[cfg(test)]
mod tests {
    use crate::fonts::{SANS_14, SANS_BOLD_28};

    #[test]
    fn glyphs_are_in_order_so_they_can_be_found() {
        for font in [&SANS_14, &SANS_BOLD_28] {
            assert!(font.glyphs.windows(2).all(|pair| pair[0].ch < pair[1].ch));
            for glyph in font.glyphs {
                assert_eq!(font.glyph(glyph.ch), Some(glyph));
                let bytes = (usize::from(glyph.width) * usize::from(glyph.height)).div_ceil(2);
                assert!(glyph.offset as usize + bytes <= font.bitmap.len());
            }
        }
    }

    #[test]
    fn what_a_font_lacks_is_a_question_mark() {
        assert_eq!(SANS_14.glyph('€').map(|g| g.ch), Some('?'));
        // The big one has only what numbers need.
        assert_eq!(SANS_BOLD_28.glyph('x'), None);
        assert_eq!(SANS_BOLD_28.glyph('°').map(|g| g.ch), Some('°'));
    }

    #[test]
    fn letters_have_solid_middles_and_soft_edges() {
        let glyph = SANS_14.glyph('O').unwrap();
        let mut levels = [false; 16];
        for row in 0..u32::from(glyph.height) {
            for column in 0..u32::from(glyph.width) {
                levels[usize::from(SANS_14.coverage(glyph, column, row))] = true;
            }
        }
        // Anti-aliased: full, empty, and some in between.
        assert!(levels[0] && levels[15]);
        assert!(levels[1..15].iter().filter(|&&seen| seen).count() >= 4);
        assert_eq!(SANS_14.width("ab"), 18);
    }
}
