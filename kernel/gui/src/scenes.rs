//! Screens made the same way everywhere, for the golden images: the host's tests, the tests on QEMU's displays and the
//! thermostat sample all build these, so what each draws can be held to the same reference.

use crate::anim::{Anim, Path, Prop};
use crate::color::Color;
use crate::draw::{Image, ImageFormat};
use crate::fonts::{SANS_14, SANS_BOLD_28};
use crate::layout::{Align, Flex, Place, Size};
use crate::screen::{Event, Full, Group, Id, Screen};
use crate::style::Theme;
use crate::widget::{Kind, Text};
use core::fmt::Write;

/// Black on white, for a monochrome screen.
pub const MONO: Theme = Theme {
    screen: Color::WHITE,
    surface: Color::WHITE,
    primary: Color::BLACK,
    on_primary: Color::WHITE,
    text: Color::BLACK,
    muted: Color::BLACK,
    focus: Color::BLACK,
    radius: 4,
    font: &SANS_14,
    big_font: &SANS_BOLD_28,
};

/// A sun, as an opacity mask made by the compiler: a disc with soft edges and eight rays.
const fn sun() -> [u8; 24 * 24] {
    let mut mask = [0u8; 24 * 24];
    let mut y = 0;
    while y < 24 {
        let mut x = 0;
        while x < 24 {
            // Distance squared from the middle, in quarter pixels.
            let dx = (x * 4 + 2) as i32 - 48;
            let dy = (y * 4 + 2) as i32 - 48;
            let d2 = dx * dx + dy * dy;
            let disc = 24 * 24;
            let edge = 28 * 28;
            let mut alpha = if d2 <= disc {
                255
            } else if d2 < edge {
                (255 * (edge - d2) / (edge - disc)) as u8 as i32
            } else {
                0
            };
            // Rays along the axes and diagonals, from 36 to 46 quarter pixels out.
            let ray = dx == 2 || dx == -2 || dy == 2 || dy == -2 || dx - dy == 0 || dx + dy == 0;
            if ray && d2 >= 36 * 36 && d2 <= 46 * 46 {
                alpha = 255;
            }
            mask[y * 24 + x] = alpha as u8;
            x += 1;
        }
        y += 1;
    }
    mask
}

static SUN_MASK: [u8; 24 * 24] = sun();

pub static SUN: Image = Image {
    width: 24,
    height: 24,
    format: ImageFormat::A8,
    data: &SUN_MASK,
};

/// One of every widget, in a light theme or another.
pub fn widgets(theme: Theme) -> Result<Screen<24>, Full> {
    let mut screen = Screen::new(320, 240, theme);
    let column = screen.add(Kind::Container, None, Place::at(0, 0, Size::Pct(100), Size::Pct(100)))?;
    screen.set_flex(column, Flex::column().gap(6).cross(Align::Stretch));
    let header = screen.add(Kind::Container, Some(column), Place::sized(Size::Grow(1), Size::Px(36)))?;
    screen.set_flex(header, Flex::row().main(Align::SpaceBetween));
    screen.add(Kind::Image { image: &SUN }, Some(header), Place::CONTENT)?;
    screen.add(Kind::label("Widgets"), Some(header), Place::CONTENT)?;
    screen.add(
        Kind::button("OK"),
        Some(header),
        Place::sized(Size::Content, Size::Px(26)),
    )?;
    let middle = screen.add(
        Kind::Container,
        Some(column),
        Place::sized(Size::Grow(1), Size::Grow(1)),
    )?;
    screen.set_flex(middle, Flex::row().gap(6).cross(Align::Stretch));
    let list = screen.add(
        Kind::list(&["Alpha", "Beta", "Gamma"]),
        Some(middle),
        Place::sized(Size::Px(90), Size::Content),
    )?;
    screen.select(list, Some(1));
    let chart = screen.add(
        Kind::chart(0, 100),
        Some(middle),
        Place::sized(Size::Grow(1), Size::Grow(1)),
    )?;
    for i in 0..32i16 {
        screen.chart_push(chart, 50 + (i * 37 % 41) - 20);
    }
    let slider = screen.add(
        Kind::slider(0, 100, 30),
        Some(column),
        Place::sized(Size::Grow(1), Size::Px(20)),
    )?;
    screen.set_value(slider, 30);
    let row = screen.add(Kind::Container, Some(column), Place::sized(Size::Grow(1), Size::Px(34)))?;
    screen.set_flex(row, Flex::row().gap(10));
    screen.add(Kind::checkbox("On", true), Some(row), Place::CONTENT)?;
    screen.add(Kind::checkbox("Off", false), Some(row), Place::CONTENT)?;
    screen.add(
        Kind::bar(0, 100, 70),
        Some(row),
        Place::sized(Size::Grow(1), Size::Px(10)),
    )?;
    Ok(screen)
}

/// What the thermostat's user changed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Change {
    /// In tenths of a degree.
    Setpoint(i32),
    Eco(bool),
    Mode(&'static str),
}

pub const MODES: [&str; 3] = ["Heat", "Cool", "Off"];

/// A thermostat: the room's temperature and its history, a setpoint set by buttons, a slider or keys, a mode, an eco
/// setting, and the heater's power, which moves to where it should be by an animation.
pub struct Thermostat {
    pub screen: Screen<24>,
    pub keys: Group<6>,
    pub temperature: Id,
    pub setpoint_label: Id,
    pub minus: Id,
    pub plus: Id,
    pub mode_label: Id,
    pub modes: Id,
    pub chart: Id,
    pub slider: Id,
    pub eco: Id,
    pub power: Id,
    /// Tenths of a degree.
    pub setpoint: i32,
    pub room: i32,
    pub mode: &'static str,
    pub eco_on: bool,
    /// How long the heater's bar takes to move, in milliseconds.
    pub power_ms: u32,
}

/// Tenths of a degree, as people read them.
fn tenths(text: &mut Text, prefix: &str, value: i32) {
    text.clear();
    let _ = write!(text, "{prefix}{}.{}°C", value / 10, value % 10);
}

impl Thermostat {
    pub fn new(theme: Theme) -> Result<Self, Full> {
        let mut screen = Screen::new(320, 240, theme);
        let column = screen.add(Kind::Container, None, Place::at(0, 0, Size::Pct(100), Size::Pct(100)))?;
        screen.set_flex(column, Flex::column().gap(6).cross(Align::Stretch));
        let header = screen.add(Kind::Container, Some(column), Place::sized(Size::Grow(1), Size::Px(32)))?;
        screen.set_flex(header, Flex::row().main(Align::SpaceBetween));
        screen.add(Kind::label("Thermostat"), Some(header), Place::CONTENT)?;
        let mode_label = screen.add(Kind::label("Heat"), Some(header), Place::CONTENT)?;
        let middle = screen.add(
            Kind::Container,
            Some(column),
            Place::sized(Size::Grow(1), Size::Grow(1)),
        )?;
        screen.set_flex(middle, Flex::row().gap(6).cross(Align::Stretch));
        let left = screen.add(
            Kind::Container,
            Some(middle),
            Place::sized(Size::Px(118), Size::Grow(1)),
        )?;
        screen.set_flex(left, Flex::column().gap(4).cross(Align::Center).main(Align::Center));
        let temperature = screen.add(Kind::big_label(""), Some(left), Place::CONTENT)?;
        let setpoint_label = screen.add(Kind::label(""), Some(left), Place::CONTENT)?;
        let buttons = screen.add(Kind::Container, Some(left), Place::sized(Size::Pct(100), Size::Px(30)))?;
        screen.set_flex(buttons, Flex::row().main(Align::SpaceEvenly));
        let mut no_frame = screen.theme().label();
        no_frame.pad = 0;
        screen.set_style(buttons, no_frame);
        let minus = screen.add(
            Kind::button("-"),
            Some(buttons),
            Place::sized(Size::Px(40), Size::Px(28)),
        )?;
        let plus = screen.add(
            Kind::button("+"),
            Some(buttons),
            Place::sized(Size::Px(40), Size::Px(28)),
        )?;
        let modes = screen.add(
            Kind::list(&MODES),
            Some(middle),
            Place::sized(Size::Px(64), Size::Content),
        )?;
        screen.select(modes, Some(0));
        let chart = screen.add(
            Kind::chart(150, 300),
            Some(middle),
            Place::sized(Size::Grow(1), Size::Grow(1)),
        )?;
        let slider = screen.add(
            Kind::slider(150, 300, 220),
            Some(column),
            Place::sized(Size::Grow(1), Size::Px(22)),
        )?;
        screen.set_step(slider, 5);
        let bottom = screen.add(Kind::Container, Some(column), Place::sized(Size::Grow(1), Size::Px(32)))?;
        screen.set_flex(bottom, Flex::row().gap(10));
        let eco = screen.add(Kind::checkbox("Eco", false), Some(bottom), Place::CONTENT)?;
        let power = screen.add(
            Kind::bar(0, 100, 0),
            Some(bottom),
            Place::sized(Size::Grow(1), Size::Px(12)),
        )?;
        let mut keys = Group::new();
        for id in [minus, plus, slider, modes, eco] {
            keys.add(&mut screen, id)?;
        }
        let mut thermostat = Thermostat {
            screen,
            keys,
            temperature,
            setpoint_label,
            minus,
            plus,
            mode_label,
            modes,
            chart,
            slider,
            eco,
            power,
            setpoint: 220,
            room: 0,
            mode: MODES[0],
            eco_on: false,
            power_ms: 400,
        };
        // A morning's readings, made up the same way everywhere.
        for i in 0..32 {
            thermostat.reading(190 + (i * 3) % 23 + i / 2);
        }
        thermostat.show_setpoint();
        thermostat.power_now();
        Ok(thermostat)
    }

    /// Where to touch a widget: its middle.
    pub fn centre_of(&self, id: Id) -> crate::geom::Point {
        let area = self.screen.widget(id).area();
        crate::geom::Point::new(area.x + area.w / 2, area.y + area.h / 2)
    }

    /// Where to touch a mode in the list: the middle of its row.
    pub fn mode_at(&self, row: u8) -> crate::geom::Point {
        let list = self.screen.widget(self.modes);
        let style = list.style(self.screen.theme());
        let height = i32::from(style.font.line_height) + style.pad;
        let area = list.area();
        crate::geom::Point::new(
            area.x + area.w / 2,
            area.y + style.border_width + i32::from(row) * height + height / 2,
        )
    }

    /// A mode, by its row in the list, as if it had been chosen there.
    pub fn set_mode(&mut self, row: u8) {
        let mode = MODES[usize::from(row).min(MODES.len() - 1)];
        self.mode = mode;
        self.screen.select(self.modes, Some(row));
        self.screen.set_text(self.mode_label, mode);
        self.power_now();
    }

    /// The room is at this, in tenths of a degree.
    pub fn reading(&mut self, room: i32) {
        self.room = room;
        let mut text = Text::EMPTY;
        tenths(&mut text, "", room);
        self.screen.set_text(self.temperature, text.as_str());
        self.screen.chart_push(self.chart, room as i16);
        self.power_now();
    }

    fn show_setpoint(&mut self) {
        let mut text = Text::EMPTY;
        tenths(&mut text, "Set ", self.setpoint);
        self.screen.set_text(self.setpoint_label, text.as_str());
        self.screen.set_value(self.slider, self.setpoint);
    }

    /// What the heater should be at, out of 100.
    pub fn power_wanted(&self) -> i32 {
        let target = if self.eco_on { self.setpoint - 20 } else { self.setpoint };
        if self.mode == "Heat" {
            ((target - self.room) * 5).clamp(0, 100)
        } else {
            0
        }
    }

    /// The heater's bar, moving to where it should be.
    fn power_now(&mut self) {
        let from = self.screen.value(self.power).unwrap_or(0);
        let to = self.power_wanted();
        if from != to {
            let anim = Anim::new(self.power.index() as u8, Prop::Value, from, to, self.power_ms).path(Path::EaseOut);
            let _ = self.screen.animate(anim);
        }
    }

    /// Acts on what the screen says happened, and says what the user changed, one at a time.
    pub fn next_change(&mut self) -> Option<Change> {
        while let Some((id, event)) = self.screen.next_event() {
            let change = match event {
                Event::Clicked if id == self.minus => Some(Change::Setpoint(self.setpoint - 5)),
                Event::Clicked if id == self.plus => Some(Change::Setpoint(self.setpoint + 5)),
                Event::ValueChanged if id == self.slider => self.screen.value(self.slider).map(Change::Setpoint),
                Event::ValueChanged if id == self.eco => self.screen.checked(self.eco).map(Change::Eco),
                Event::ValueChanged if id == self.modes => self
                    .screen
                    .selected(self.modes)
                    .map(|row| Change::Mode(MODES[usize::from(row)])),
                _ => None,
            };
            match change {
                Some(Change::Setpoint(value)) => {
                    let value = value.clamp(150, 300);
                    if value == self.setpoint {
                        continue;
                    }
                    self.setpoint = value;
                    self.show_setpoint();
                    self.power_now();
                    return Some(Change::Setpoint(value));
                }
                Some(Change::Eco(on)) => {
                    self.eco_on = on;
                    self.power_now();
                    return change;
                }
                Some(Change::Mode(mode)) => {
                    self.mode = mode;
                    self.screen.set_text(self.mode_label, mode);
                    self.power_now();
                    return change;
                }
                None => {}
            }
        }
        None
    }
}
