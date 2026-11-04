//! The widgets: what each holds, how big its content is, and how it's drawn. A screen holds them and does the rest.

use crate::buf::DrawBuf;
use crate::draw::{self, Image, RectDsc};
use crate::geom::{Point, Rect};
use crate::layout::{Flex, Place};
use crate::style::{State, Style, Theme};

/// Text a widget owns, up to `TEXT_CAPACITY` bytes, cut at a character boundary if it's longer. Written with
/// `core::fmt::Write`, so `write!` makes it.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Text {
    bytes: [u8; TEXT_CAPACITY],
    len: u8,
}

pub const TEXT_CAPACITY: usize = 31;

impl Text {
    pub const EMPTY: Text = Text {
        bytes: [0; TEXT_CAPACITY],
        len: 0,
    };

    pub fn new(text: &str) -> Text {
        let mut out = Text::EMPTY;
        let _ = core::fmt::Write::write_str(&mut out, text);
        out
    }

    pub fn as_str(&self) -> &str {
        // Only ever whole characters are put in.
        core::str::from_utf8(&self.bytes[..usize::from(self.len)]).unwrap_or("")
    }

    pub fn clear(&mut self) {
        self.len = 0;
    }
}

impl core::fmt::Write for Text {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        for ch in s.chars() {
            let mut encoded = [0; 4];
            let encoded = ch.encode_utf8(&mut encoded).as_bytes();
            let at = usize::from(self.len);
            if at + encoded.len() > TEXT_CAPACITY {
                return Err(core::fmt::Error);
            }
            self.bytes[at..at + encoded.len()].copy_from_slice(encoded);
            self.len += encoded.len() as u8;
        }
        Ok(())
    }
}

impl core::fmt::Debug for Text {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        self.as_str().fmt(f)
    }
}

/// How many points a chart holds; a new one past that pushes the oldest out.
pub const CHART_POINTS: usize = 32;

/// What a widget is, and what it holds.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    /// Holds others, laid out by its `flex` or at their places.
    Container,
    Label {
        text: Text,
        big: bool,
    },
    Button {
        text: Text,
    },
    /// A value between two, set by dragging its knob or by keys.
    Slider {
        min: i32,
        max: i32,
        value: i32,
        step: i32,
    },
    Checkbox {
        text: Text,
        checked: bool,
    },
    /// A value shown, not set.
    Bar {
        min: i32,
        max: i32,
        value: i32,
    },
    /// Rows of text, one of which may be chosen.
    List {
        items: &'static [&'static str],
        selected: Option<u8>,
    },
    /// A line through points spread evenly across it, between `min` at the bottom and `max` at the top.
    Chart {
        points: [i16; CHART_POINTS],
        len: u8,
        min: i16,
        max: i16,
    },
    Image {
        image: &'static Image,
    },
}

impl Kind {
    pub fn label(text: &str) -> Kind {
        Kind::Label {
            text: Text::new(text),
            big: false,
        }
    }

    /// In the theme's big font, for a reading.
    pub fn big_label(text: &str) -> Kind {
        Kind::Label {
            text: Text::new(text),
            big: true,
        }
    }

    pub fn button(text: &str) -> Kind {
        Kind::Button { text: Text::new(text) }
    }

    pub fn checkbox(text: &str, checked: bool) -> Kind {
        Kind::Checkbox {
            text: Text::new(text),
            checked,
        }
    }

    pub const fn slider(min: i32, max: i32, value: i32) -> Kind {
        Kind::Slider {
            min,
            max,
            value,
            step: 1,
        }
    }

    pub const fn bar(min: i32, max: i32, value: i32) -> Kind {
        Kind::Bar { min, max, value }
    }

    pub const fn list(items: &'static [&'static str]) -> Kind {
        Kind::List { items, selected: None }
    }

    pub const fn chart(min: i16, max: i16) -> Kind {
        Kind::Chart {
            points: [0; CHART_POINTS],
            len: 0,
            min,
            max,
        }
    }

    /// Whether a pointer or keys do anything to it.
    pub const fn is_interactive(&self) -> bool {
        matches!(
            self,
            Kind::Button { .. } | Kind::Slider { .. } | Kind::Checkbox { .. } | Kind::List { .. }
        )
    }
}

/// A widget on a screen.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Widget {
    pub kind: Kind,
    pub parent: Option<u8>,
    pub place: Place,
    /// How it lays out its children, if it does.
    pub flex: Option<Flex>,
    /// Its own style, instead of its theme's.
    pub style: Option<Style>,
    pub hidden: bool,
    pub disabled: bool,
    pub(crate) pressed: bool,
    pub(crate) focused: bool,
    /// In a focus group, so a click focuses it too.
    pub(crate) focusable: bool,
    /// Where layout put it, on the screen.
    pub(crate) area: Rect,
}

impl Widget {
    pub const fn new(kind: Kind, parent: Option<u8>, place: Place) -> Widget {
        Widget {
            kind,
            parent,
            place,
            flex: None,
            style: None,
            hidden: false,
            disabled: false,
            pressed: false,
            focused: false,
            focusable: false,
            area: Rect::EMPTY,
        }
    }

    pub fn area(&self) -> Rect {
        self.area
    }

    pub fn state(&self) -> State {
        State {
            pressed: self.pressed,
            focused: self.focused,
            checked: matches!(self.kind, Kind::Checkbox { checked: true, .. }),
            disabled: self.disabled,
        }
    }

    /// Its main part's style, before its state changes it.
    pub fn base_style(&self, theme: &Theme) -> Style {
        if let Some(style) = self.style {
            return style;
        }
        match self.kind {
            Kind::Container | Kind::List { .. } | Kind::Chart { .. } => theme.surface(),
            Kind::Button { .. } => theme.button(),
            Kind::Label { big, .. } => {
                let mut style = theme.label();
                if big {
                    style.font = theme.big_font;
                }
                style
            }
            Kind::Slider { .. } | Kind::Bar { .. } | Kind::Checkbox { .. } | Kind::Image { .. } => {
                let mut style = theme.label();
                style.accent = theme.primary;
                style.bg_color = theme.muted;
                style.radius = theme.radius;
                style
            }
        }
    }

    pub fn style(&self, theme: &Theme) -> Style {
        theme.with_state(self.base_style(theme), self.state())
    }

    /// How big its content would like to be.
    pub fn content_size(&self, theme: &Theme) -> (i32, i32) {
        let style = self.base_style(theme);
        let line = i32::from(style.font.line_height);
        match &self.kind {
            Kind::Container => (0, 0),
            Kind::Label { text, .. } => (style.font.width(text.as_str()), line),
            Kind::Button { text } => (style.font.width(text.as_str()) + 2 * style.pad, line + style.pad),
            Kind::Checkbox { text, .. } => (line + 6 + style.font.width(text.as_str()), line),
            Kind::Slider { .. } => (120, 20),
            Kind::Bar { .. } => (120, 10),
            Kind::List { items, .. } => (120, items.len() as i32 * list_row(&style) + 2 * style.border_width),
            Kind::Chart { .. } => (160, 80),
            Kind::Image { image } => (i32::from(image.width), i32::from(image.height)),
        }
    }

    /// Where on a slider or bar the value has filled to.
    fn fill_width(min: i32, max: i32, value: i32, width: i32) -> i32 {
        if max <= min {
            return 0;
        }
        let value = value.clamp(min, max);
        ((i64::from(value - min) * i64::from(width) + i64::from(max - min) / 2) / i64::from(max - min)) as i32
    }

    /// The value a slider would have with its knob at `x`.
    pub(crate) fn slider_value_at(&self, x: i32) -> Option<i32> {
        let Kind::Slider { min, max, step, .. } = self.kind else {
            return None;
        };
        let track = self.slider_track();
        if track.w <= 0 || max <= min {
            return Some(min);
        }
        let along = (x - track.x).clamp(0, track.w);
        let raw = i64::from(along) * i64::from(max - min) / i64::from(track.w);
        let step = i64::from(step.max(1));
        let value = i64::from(min) + (raw + step / 2) / step * step;
        Some((value as i32).clamp(min, max))
    }

    /// A slider's track, leaving room for its knob at each end.
    fn slider_track(&self) -> Rect {
        let knob = self.area.h / 2;
        Rect::new(
            self.area.x + knob,
            self.area.y + self.area.h / 2 - 3,
            self.area.w - 2 * knob,
            6,
        )
    }

    /// Which of a list's rows is at `y`.
    pub(crate) fn list_row_at(&self, theme: &Theme, y: i32) -> Option<u8> {
        let Kind::List { items, .. } = self.kind else {
            return None;
        };
        let style = self.style(theme);
        let row = (y - self.area.y - style.border_width) / list_row(&style);
        (row >= 0 && (row as usize) < items.len()).then_some(row as u8)
    }

    /// Draws it, into whatever of it is in the buffer's clip.
    pub fn draw(&self, buf: &mut DrawBuf, theme: &Theme) {
        let style = self.style(theme);
        let area = self.area;
        let text_opa = 255;
        let frame = RectDsc {
            radius: style.radius,
            bg_color: style.bg_color,
            bg_opa: style.bg_opa,
            border_color: style.border_color,
            border_width: style.border_width,
            border_opa: style.border_opa,
        };
        match &self.kind {
            Kind::Container => draw::rect(buf, area, &frame),
            Kind::Label { text, .. } => {
                draw::rect(buf, area, &frame);
                let line = i32::from(style.font.line_height);
                let at = Point::new(area.x + style.pad, area.y + (area.h - line) / 2);
                draw::text(buf, at, text.as_str(), style.font, style.text_color, text_opa);
            }
            Kind::Button { text } => {
                draw::rect(buf, area, &frame);
                let width = style.font.width(text.as_str());
                let line = i32::from(style.font.line_height);
                let at = Point::new(area.x + (area.w - width) / 2, area.y + (area.h - line) / 2);
                draw::text(buf, at, text.as_str(), style.font, style.text_color, text_opa);
            }
            Kind::Checkbox { text, checked } => {
                let line = i32::from(style.font.line_height);
                let size = line.min(area.h);
                let check = Rect::new(area.x, area.y + (area.h - size) / 2, size, size);
                let mut box_style = frame;
                box_style.radius = style.radius / 2;
                box_style.bg_opa = 255;
                box_style.bg_color = if *checked { style.accent } else { theme.surface };
                box_style.border_color = if style.border_width > 0 {
                    style.border_color
                } else {
                    theme.muted
                };
                box_style.border_width = style.border_width.max(if *checked { 0 } else { 2 });
                draw::rect(buf, check, &box_style);
                if *checked {
                    // A tick, in two strokes.
                    let (x, y, s) = (check.x, check.y, size);
                    let mark = theme.on_primary;
                    draw::line(
                        buf,
                        Point::new(x + s / 4, y + s / 2),
                        Point::new(x + s * 2 / 5, y + s * 2 / 3),
                        2,
                        mark,
                        255,
                    );
                    draw::line(
                        buf,
                        Point::new(x + s * 2 / 5, y + s * 2 / 3),
                        Point::new(x + s * 3 / 4, y + s / 3),
                        2,
                        mark,
                        255,
                    );
                }
                let at = Point::new(check.right() + 6, area.y + (area.h - line) / 2);
                draw::text(buf, at, text.as_str(), style.font, style.text_color, text_opa);
            }
            Kind::Slider { min, max, value, .. } => {
                let track = self.slider_track();
                let fill = Self::fill_width(*min, *max, *value, track.w);
                draw::fill_rounded(buf, track, 3, style.bg_color, 255);
                draw::fill_rounded(buf, Rect::new(track.x, track.y, fill, track.h), 3, style.accent, 255);
                let knob = area.h / 2;
                let centre = track.x + fill;
                let knob_area = Rect::new(centre - knob, area.y, 2 * knob, area.h);
                draw::fill_rounded(buf, knob_area, knob, style.accent, 255);
                draw::fill_rounded(buf, knob_area.inset(3), knob - 3, theme.surface, 255);
                if style.border_width > 0 {
                    draw::border(buf, knob_area, knob, style.border_width, style.border_color, 255);
                }
            }
            Kind::Bar { min, max, value } => {
                let radius = style.radius.min(area.h / 2);
                draw::fill_rounded(buf, area, radius, style.bg_color, 255);
                let fill = Self::fill_width(*min, *max, *value, area.w);
                draw::fill_rounded(buf, Rect::new(area.x, area.y, fill, area.h), radius, style.accent, 255);
            }
            Kind::List { items, selected } => {
                draw::rect(buf, area, &frame);
                let row = list_row(&style);
                let inner = area.inset(style.border_width);
                let clip = buf.set_clip(buf.clip().intersect(&inner));
                for (index, item) in items.iter().enumerate() {
                    let top = inner.y + index as i32 * row;
                    let row_area = Rect::new(inner.x, top, inner.w, row);
                    if !row_area.intersects(&buf.clip()) {
                        continue;
                    }
                    let mut color = style.text_color;
                    if *selected == Some(index as u8) {
                        buf.fill(row_area, style.accent, 255);
                        color = theme.on_primary;
                    } else if index > 0 {
                        buf.fill(Rect::new(inner.x + 4, top, inner.w - 8, 1), theme.muted, 255);
                    }
                    let line = i32::from(style.font.line_height);
                    let at = Point::new(inner.x + style.pad, top + (row - line) / 2);
                    draw::text(buf, at, item, style.font, color, 255);
                }
                buf.set_clip(clip);
            }
            Kind::Chart { points, len, min, max } => {
                draw::rect(buf, area, &frame);
                let inner = area.inset(style.pad);
                // Grid lines: a quarter of the way each.
                for quarter in 1..4 {
                    let y = inner.y + inner.h * quarter / 4;
                    buf.fill(Rect::new(inner.x, y, inner.w, 1), theme.muted, 255);
                }
                let count = i32::from(*len);
                let span = (i32::from(*max) - i32::from(*min)).max(1);
                let at = |index: i32, value: i16| {
                    let x = inner.x
                        + if count > 1 {
                            index * (inner.w - 1) / (CHART_POINTS as i32 - 1)
                        } else {
                            0
                        };
                    let value = i32::from(value).clamp(i32::from(*min), i32::from(*max)) - i32::from(*min);
                    Point::new(x, inner.bottom() - 1 - value * (inner.h - 1) / span)
                };
                for index in 1..count {
                    let from = at(index - 1, points[(index - 1) as usize]);
                    let to = at(index, points[index as usize]);
                    draw::line(buf, from, to, style.line_width, style.accent, 255);
                }
            }
            Kind::Image { image } => draw::image(buf, Point::new(area.x, area.y), image, style.accent, 255),
        }
    }
}

/// How tall a list's row is.
fn list_row(style: &Style) -> i32 {
    i32::from(style.font.line_height) + style.pad
}

/// What a chart holds after a point is added.
pub(crate) fn chart_push(points: &mut [i16; CHART_POINTS], len: &mut u8, value: i16) {
    if usize::from(*len) == CHART_POINTS {
        points.copy_within(1.., 0);
        points[CHART_POINTS - 1] = value;
    } else {
        points[usize::from(*len)] = value;
        *len += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::fmt::Write;

    #[test]
    fn text_keeps_whole_characters_up_to_its_capacity() {
        let mut text = Text::new("21.5°C");
        assert_eq!(text.as_str(), "21.5°C");
        text.clear();
        assert!(write!(text, "{}", "x".repeat(40)).is_err());
        assert_eq!(text.as_str().len(), TEXT_CAPACITY);
        let mut text = Text::new(&"y".repeat(TEXT_CAPACITY - 1));
        // A two-byte character that doesn't fit isn't half put in.
        assert!(text.write_str("°").is_err());
        assert_eq!(text.as_str().len(), TEXT_CAPACITY - 1);
    }

    #[test]
    fn a_chart_drops_its_oldest_when_full() {
        let mut points = [0; CHART_POINTS];
        let mut len = 0;
        for value in 0..40 {
            chart_push(&mut points, &mut len, value);
        }
        assert_eq!(usize::from(len), CHART_POINTS);
        assert_eq!(points[0], 8);
        assert_eq!(points[CHART_POINTS - 1], 39);
    }

    #[test]
    fn a_slider_value_follows_its_knob_in_steps() {
        let mut slider = Widget::new(
            Kind::Slider {
                min: 10,
                max: 30,
                value: 10,
                step: 5,
            },
            None,
            Place::CONTENT,
        );
        slider.area = Rect::new(0, 0, 120, 20);
        // The track is 10 to 110.
        assert_eq!(slider.slider_value_at(0), Some(10));
        assert_eq!(slider.slider_value_at(60), Some(20));
        assert_eq!(slider.slider_value_at(64), Some(20));
        assert_eq!(slider.slider_value_at(75), Some(25));
        assert_eq!(slider.slider_value_at(500), Some(30));
        assert_eq!(Widget::fill_width(0, 100, 50, 200), 100);
        assert_eq!(Widget::fill_width(0, 100, 150, 200), 200);
    }
}
