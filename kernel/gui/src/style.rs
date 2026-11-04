//! Styles, and the themes that give every widget one by its kind and state. A widget can have a style of its own,
//! which replaces its theme's for its main part.

use crate::color::{Color, Opa};
use crate::font::Font;
use crate::fonts::{SANS_14, SANS_BOLD_28};

/// How a part of a widget looks.
#[derive(Clone, Copy)]
pub struct Style {
    pub bg_color: Color,
    pub bg_opa: Opa,
    pub border_color: Color,
    pub border_width: i32,
    pub border_opa: Opa,
    pub radius: i32,
    /// Between the edge and what's inside: text, or a container's children.
    pub pad: i32,
    pub text_color: Color,
    pub font: &'static Font,
    /// What a slider, bar or checkbox fills with, and a chart's line.
    pub accent: Color,
    /// A chart's line.
    pub line_width: i32,
}

impl Style {
    /// Nothing drawn but text.
    pub const fn transparent(text_color: Color, font: &'static Font) -> Self {
        Style {
            bg_color: Color::WHITE,
            bg_opa: 0,
            border_color: Color::BLACK,
            border_width: 0,
            border_opa: 255,
            radius: 0,
            pad: 0,
            text_color,
            font,
            accent: text_color,
            line_width: 2,
        }
    }
}

impl PartialEq for Style {
    fn eq(&self, other: &Self) -> bool {
        self.bg_color == other.bg_color
            && self.bg_opa == other.bg_opa
            && self.border_color == other.border_color
            && self.border_width == other.border_width
            && self.border_opa == other.border_opa
            && self.radius == other.radius
            && self.pad == other.pad
            && self.text_color == other.text_color
            && core::ptr::eq(self.font, other.font)
            && self.accent == other.accent
            && self.line_width == other.line_width
    }
}

impl core::fmt::Debug for Style {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Style")
            .field("bg_color", &self.bg_color)
            .field("radius", &self.radius)
            .finish()
    }
}

/// What state a widget is in, for how it's drawn.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct State {
    pub pressed: bool,
    pub focused: bool,
    pub checked: bool,
    pub disabled: bool,
}

/// The colours and fonts a whole screen is drawn in, as LVGL's default theme gives a palette and fonts.
#[derive(Clone, Copy)]
pub struct Theme {
    pub screen: Color,
    /// A container's, a list's and a chart's background.
    pub surface: Color,
    pub primary: Color,
    /// Text on `primary`.
    pub on_primary: Color,
    pub text: Color,
    /// What a slider's or bar's track and an unchecked box are.
    pub muted: Color,
    pub focus: Color,
    pub radius: i32,
    pub font: &'static Font,
    /// For readings: see `Label::big`.
    pub big_font: &'static Font,
}

impl Theme {
    pub const LIGHT: Theme = Theme {
        screen: Color::hex(0xf0f2f5),
        surface: Color::hex(0xffffff),
        primary: Color::hex(0x2196f3),
        on_primary: Color::hex(0xffffff),
        text: Color::hex(0x212121),
        muted: Color::hex(0xc8ccd2),
        focus: Color::hex(0xff9800),
        radius: 6,
        font: &SANS_14,
        big_font: &SANS_BOLD_28,
    };

    pub const DARK: Theme = Theme {
        screen: Color::hex(0x15171a),
        surface: Color::hex(0x24272c),
        primary: Color::hex(0xe5533d),
        on_primary: Color::hex(0xffffff),
        text: Color::hex(0xe8eaed),
        muted: Color::hex(0x4a4f57),
        focus: Color::hex(0x4fc3f7),
        radius: 8,
        font: &SANS_14,
        big_font: &SANS_BOLD_28,
    };

    /// A surface: containers, lists and charts.
    pub const fn surface(&self) -> Style {
        Style {
            bg_color: self.surface,
            bg_opa: 255,
            border_color: self.muted,
            border_width: 1,
            border_opa: 255,
            radius: self.radius,
            pad: 6,
            text_color: self.text,
            font: self.font,
            accent: self.primary,
            line_width: 2,
        }
    }

    pub const fn button(&self) -> Style {
        Style {
            bg_color: self.primary,
            bg_opa: 255,
            border_color: self.primary,
            border_width: 0,
            border_opa: 255,
            radius: self.radius,
            pad: 8,
            text_color: self.on_primary,
            font: self.font,
            accent: self.primary,
            line_width: 2,
        }
    }

    pub const fn label(&self) -> Style {
        Style::transparent(self.text, self.font)
    }

    /// What a widget is drawn with in a state: `base` darkened when pressed, faded when disabled, and with the focus
    /// colour's border when focused.
    pub fn with_state(&self, base: Style, state: State) -> Style {
        let mut style = base;
        if state.pressed {
            style.bg_color = style.bg_color.lighten(-60);
            style.accent = style.accent.lighten(-60);
        }
        if state.disabled {
            style.bg_color = style.bg_color.mix(self.screen, 128);
            style.text_color = style.text_color.mix(self.screen, 128);
            style.accent = self.muted;
        }
        if state.focused {
            style.border_color = self.focus;
            style.border_width = style.border_width.max(2);
            style.border_opa = 255;
        }
        style
    }
}
