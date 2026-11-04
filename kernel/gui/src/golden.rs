//! The golden images: scenes drawn on the host, a strip at a time as a display would get them, held pixel for pixel
//! to the PPM files in `kernel/gui/golden`. The same files are what QEMU's displays are held to, by `screendump`, in
//! `tests/gui`.
//!
//! When one differs, what was drawn is written to the test's outputs, as `<name>.ppm`, to look at, and to copy over
//! the reference if the change is meant: `bazel-testlogs/kernel/gui/gui_test/test.outputs/`.

use crate::buf::{ColorFormat, DrawBuf};
use crate::geom::{Point, Rect};
use crate::input::{Calibration, Decoder, Input, Key};
use crate::scenes::{self, Change, MODES, Thermostat};
use crate::screen::Screen;
use crate::style::Theme;
use std::string::String;
use std::vec;
use std::vec::Vec;

/// A display in memory: what's been flushed to it, in its own format.
pub struct Panel {
    pub format: ColorFormat,
    pub width: i32,
    pub height: i32,
    pub frame: Vec<u8>,
    pub flushes: Vec<Rect>,
}

impl Panel {
    pub fn new(format: ColorFormat, width: i32, height: i32) -> Self {
        Panel {
            format,
            width,
            height,
            frame: vec![0; format.row_bytes(width as usize) * height as usize],
            flushes: Vec::new(),
        }
    }

    /// Takes a strip, as a display driver's `write` would.
    pub fn flush(&mut self, area: Rect, pixels: &[u8]) {
        self.flushes.push(area);
        let stride = self.format.row_bytes(self.width as usize);
        let row = self.format.row_bytes(area.w as usize);
        let skip = match self.format {
            ColorFormat::Mono => {
                assert_eq!(area.x % 8, 0, "a monochrome strip starts on a byte");
                area.x as usize / 8
            }
            format => format.row_bytes(area.x as usize),
        };
        for line in 0..area.h as usize {
            let to = (area.y as usize + line) * stride + skip;
            self.frame[to..to + row].copy_from_slice(&pixels[line * row..(line + 1) * row]);
        }
    }

    /// Draws what's dirty through a buffer of `rows` rows.
    pub fn render<const N: usize>(&mut self, screen: &mut Screen<N>, rows: usize) -> u32 {
        let mut strip = vec![0u8; self.format.row_bytes(self.width as usize) * rows];
        screen
            .render(self.format, &mut strip, |area, pixels| self.flush(area, pixels))
            .unwrap()
    }

    /// As red, green and blue, as a PPM has them and QEMU's displays show them.
    pub fn rgb(&mut self) -> Vec<u8> {
        let (format, width, height) = (self.format, self.width, self.height);
        let buf = DrawBuf::new(&mut self.frame, format, Rect::new(0, 0, width, height)).unwrap();
        let mut out = Vec::new();
        for y in 0..height {
            for x in 0..width {
                let color = buf.get(x, y);
                out.extend_from_slice(&[color.r, color.g, color.b]);
            }
        }
        out
    }
}

pub fn ppm(width: i32, height: i32, rgb: &[u8]) -> Vec<u8> {
    let mut out = std::format!("P6\n{width} {height}\n255\n").into_bytes();
    out.extend_from_slice(rgb);
    out
}

/// A PPM's size and pixels.
pub fn read_ppm(bytes: &[u8]) -> (i32, i32, Vec<u8>) {
    let mut fields = Vec::new();
    let mut at = 0;
    while fields.len() < 4 {
        while bytes[at].is_ascii_whitespace() {
            at += 1;
        }
        let start = at;
        while !bytes[at].is_ascii_whitespace() {
            at += 1;
        }
        fields.push(String::from_utf8_lossy(&bytes[start..at]).into_owned());
    }
    assert_eq!(fields[0], "P6");
    assert_eq!(fields[3], "255");
    (
        fields[1].parse().unwrap(),
        fields[2].parse().unwrap(),
        bytes[at + 1..].to_vec(),
    )
}

fn golden_dir() -> std::path::PathBuf {
    std::path::PathBuf::from(env!("HERMES_GUI_GOLDEN"))
}

/// Holds what's on the panel to the reference of this name, exactly.
pub fn check(name: &str, panel: &mut Panel) {
    let rgb = panel.rgb();
    let path = golden_dir().join(std::format!("{name}.ppm"));
    let reference = std::fs::read(&path).ok().map(|bytes| read_ppm(&bytes));
    let differ = match &reference {
        Some((w, h, pixels)) => {
            assert_eq!((*w, *h), (panel.width, panel.height), "{name}: another size");
            pixels.chunks(3).zip(rgb.chunks(3)).filter(|(a, b)| a != b).count()
        }
        None => usize::MAX,
    };
    if differ != 0 {
        if let Ok(out) = std::env::var("TEST_UNDECLARED_OUTPUTS_DIR") {
            let _ = std::fs::write(
                std::path::Path::new(&out).join(std::format!("{name}.ppm")),
                ppm(panel.width, panel.height, &rgb),
            );
        }
        panic!("{name}: {differ} pixels differ from {}", path.display());
    }
}

/// What the thermostat's user does in `tests/gui` and the sample, on QEMU: two presses of +, Cool from the list,
/// Eco on, then by keys, three Tabs to the slider and one Right. Gives the events as a tablet and a keyboard would.
pub fn operate(thermostat: &mut Thermostat, mut changes: impl FnMut(Change)) {
    let calibration = Calibration::qemu(320, 240);
    let mut decoder = Decoder::new(calibration);
    let mut send = |thermostat: &mut Thermostat, events: &[(u16, u16, i32)]| {
        for &(kind, code, value) in events {
            if let Some(input) = decoder.event(kind, code, value) {
                let keys = &thermostat.keys;
                keys.input(&mut thermostat.screen, input);
            }
        }
        while let Some(change) = thermostat.next_change() {
            changes(change);
        }
    };
    let touch = |at: Point| {
        let x = Calibration::axis_for(at.x, calibration.x_range, 320);
        let y = Calibration::axis_for(at.y, calibration.y_range, 240);
        [(3, 0, x), (3, 1, y), (1, 0x110, 1), (0, 0, 0)]
    };
    let release = [(1, 0x110, 0), (0, 0, 0)];
    for target in [
        thermostat.centre_of(thermostat.plus),
        thermostat.centre_of(thermostat.plus),
        thermostat.mode_at(1),
    ] {
        send(thermostat, &touch(target));
        send(thermostat, &release);
    }
    let eco = thermostat.centre_of(thermostat.eco);
    // The box is at the checkbox's left.
    let eco = Point::new(thermostat.screen.widget(thermostat.eco).area().x + 6, eco.y);
    send(thermostat, &touch(eco));
    send(thermostat, &release);
    for code in [15, 15, 15, 106] {
        send(thermostat, &[(1, code, 1), (0, 0, 0), (1, code, 0), (0, 0, 0)]);
    }
}

fn settle(thermostat: &mut Thermostat) {
    thermostat.screen.tick(0);
    thermostat.screen.tick(60_000);
}

#[test]
fn widgets_in_each_format_and_theme() {
    for (name, format, theme) in [
        ("widgets_light", ColorFormat::Xrgb8888, Theme::LIGHT),
        ("widgets_dark_565", ColorFormat::Rgb565, Theme::DARK),
        ("widgets_mono", ColorFormat::Mono, scenes::MONO),
    ] {
        let mut screen = scenes::widgets(theme).unwrap();
        let mut panel = Panel::new(format, 320, 240);
        panel.render(&mut screen, 12);
        check(name, &mut panel);
    }
}

#[test]
fn the_thermostat_as_it_starts_and_after_its_user() {
    for (suffix, format) in [("888", ColorFormat::Xrgb8888), ("565", ColorFormat::Rgb565)] {
        let mut thermostat = Thermostat::new(Theme::DARK).unwrap();
        settle(&mut thermostat);
        let mut panel = Panel::new(format, 320, 240);
        panel.render(&mut thermostat.screen, 16);
        check(&std::format!("thermostat_{suffix}"), &mut panel);
        let mut seen = Vec::new();
        operate(&mut thermostat, |change| seen.push(change));
        assert_eq!(
            seen,
            [
                Change::Setpoint(225),
                Change::Setpoint(230),
                Change::Mode(MODES[1]),
                Change::Eco(true),
                Change::Setpoint(235),
            ]
        );
        assert_eq!(thermostat.screen.focused(), Some(thermostat.slider));
        settle(&mut thermostat);
        panel.render(&mut thermostat.screen, 16);
        check(&std::format!("thermostat_after_{suffix}"), &mut panel);
    }
}

/// Draws a screen whole, into a buffer of all of it at once.
fn whole<const N: usize>(screen: &mut Screen<N>, format: ColorFormat) -> Vec<u8> {
    screen.invalidate_all();
    let mut panel = Panel::new(format, 320, 240);
    panel.render(screen, 240);
    panel.rgb()
}

#[test]
fn strips_of_any_size_draw_what_the_whole_does() {
    for format in [ColorFormat::Rgb565, ColorFormat::Xrgb8888, ColorFormat::Mono] {
        let mut screen = scenes::widgets(Theme::LIGHT).unwrap();
        let reference = whole(&mut screen, format);
        for rows in [1, 7, 33] {
            screen.invalidate_all();
            let mut panel = Panel::new(format, 320, 240);
            let flushes = panel.render(&mut screen, rows);
            assert_eq!(flushes as usize, 240usize.div_ceil(rows));
            assert!(panel.rgb() == reference, "{format:?} in strips of {rows}");
        }
    }
}

#[test]
fn what_is_redrawn_after_a_change_is_what_drawing_it_all_would_give() {
    let mut thermostat = Thermostat::new(Theme::LIGHT).unwrap();
    settle(&mut thermostat);
    let mut panel = Panel::new(ColorFormat::Rgb565, 320, 240);
    panel.render(&mut thermostat.screen, 10);
    operate(&mut thermostat, |_| {});
    // Half way through the heater's animation, then at its end, each drawn only where it's changed.
    thermostat.screen.tick(0);
    thermostat.screen.tick(150);
    panel.flushes.clear();
    panel.render(&mut thermostat.screen, 10);
    let redrawn: i64 = panel.flushes.iter().map(Rect::area).sum();
    assert!(redrawn < 320 * 240 / 2, "{redrawn} pixels redrawn");
    let mut fresh = Panel::new(ColorFormat::Rgb565, 320, 240);
    thermostat.screen.invalidate_all();
    fresh.render(&mut thermostat.screen, 240);
    assert!(panel.rgb() == fresh.rgb());
    thermostat.screen.tick(60_000);
    panel.render(&mut thermostat.screen, 10);
    thermostat.screen.invalidate_all();
    fresh.render(&mut thermostat.screen, 240);
    assert!(panel.rgb() == fresh.rgb());
}

#[test]
fn a_press_redraws_only_its_button() {
    let mut thermostat = Thermostat::new(Theme::LIGHT).unwrap();
    settle(&mut thermostat);
    let mut panel = Panel::new(ColorFormat::Rgb565, 320, 240);
    panel.render(&mut thermostat.screen, 10);
    let plus = thermostat.screen.widget(thermostat.plus).area();
    thermostat.screen.pointer(thermostat.centre_of(thermostat.plus), true);
    assert_eq!(thermostat.screen.dirty(), &[plus]);
    panel.flushes.clear();
    panel.render(&mut thermostat.screen, 10);
    assert!(panel.flushes.iter().all(|strip| plus.contains_rect(strip)));
    assert!(thermostat.screen.dirty().is_empty());
}

#[test]
fn hiding_a_widget_redraws_where_it_was() {
    let mut thermostat = Thermostat::new(Theme::LIGHT).unwrap();
    settle(&mut thermostat);
    let mut panel = Panel::new(ColorFormat::Rgb565, 320, 240);
    panel.render(&mut thermostat.screen, 10);
    // The bottom row's last: nothing moves into its place, so only where it was shows it's gone.
    thermostat.screen.set_hidden(thermostat.power, true);
    panel.render(&mut thermostat.screen, 10);
    let mut fresh = Panel::new(ColorFormat::Rgb565, 320, 240);
    thermostat.screen.invalidate_all();
    fresh.render(&mut thermostat.screen, 240);
    assert!(panel.rgb() == fresh.rgb());
}

#[test]
fn a_widget_is_clipped_to_its_parent() {
    use crate::layout::{Place, Size};
    use crate::widget::Kind;
    let mut screen: Screen<4> = Screen::new(320, 240, Theme::LIGHT);
    let parent = screen
        .add(Kind::Container, None, Place::at(10, 10, Size::Px(50), Size::Px(30)))
        .unwrap();
    // Much bigger than its parent, and starting outside it.
    let child = screen
        .add(
            Kind::button(""),
            Some(parent),
            Place::at(-40, -40, Size::Px(300), Size::Px(300)),
        )
        .unwrap();
    let mut panel = Panel::new(ColorFormat::Xrgb8888, 320, 240);
    panel.render(&mut screen, 240);
    let rgb = panel.rgb();
    let at = |x: i32, y: i32| &rgb[(y as usize * 320 + x as usize) * 3..][..3];
    let background = at(0, 0).to_vec();
    let button = Theme::LIGHT.primary;
    assert_eq!(at(30, 25), &[button.r, button.g, button.b]);
    for (x, y) in [(9, 25), (60, 25), (30, 9), (30, 40), (200, 200)] {
        assert_eq!(at(x, y), &background[..], "{x} {y}");
    }
    // And can't be pressed outside it either.
    assert_eq!(screen.hit_test(Point::new(30, 25)), Some(child));
    assert_eq!(screen.hit_test(Point::new(100, 100)), None);
}

#[test]
fn keys_alone_can_do_everything() {
    let mut thermostat = Thermostat::new(Theme::LIGHT).unwrap();
    let mut seen = Vec::new();
    let mut press = |thermostat: &mut Thermostat, keys: &[Key]| {
        for &key in keys {
            let group = &thermostat.keys;
            group.key(&mut thermostat.screen, key);
            while let Some(change) = thermostat.next_change() {
                seen.push(change);
            }
        }
    };
    // Minus first, then plus: Enter on each.
    press(
        &mut thermostat,
        &[Key::Next, Key::Enter, Key::Next, Key::Enter, Key::Enter],
    );
    // To the list, and down it; to Eco, and on; Prev goes back to the list.
    press(
        &mut thermostat,
        &[
            Key::Next,
            Key::Next,
            Key::Down,
            Key::Down,
            Key::Down,
            Key::Next,
            Key::Enter,
            Key::Prev,
        ],
    );
    assert_eq!(thermostat.screen.focused(), Some(thermostat.modes));
    // Round from the last to the first.
    press(&mut thermostat, &[Key::Next, Key::Next]);
    assert_eq!(thermostat.screen.focused(), Some(thermostat.minus));
    assert_eq!(
        seen,
        [
            Change::Setpoint(215),
            Change::Setpoint(220),
            Change::Setpoint(225),
            Change::Mode("Cool"),
            Change::Mode("Off"),
            Change::Eco(true),
        ]
    );
}

#[test]
fn focus_skips_what_is_disabled_or_hidden_and_a_click_moves_it() {
    let mut thermostat = Thermostat::new(Theme::LIGHT).unwrap();
    thermostat.screen.set_disabled(thermostat.plus, true);
    thermostat.screen.set_hidden(thermostat.slider, true);
    let keys = &thermostat.keys;
    keys.key(&mut thermostat.screen, Key::Next);
    assert_eq!(thermostat.screen.focused(), Some(thermostat.minus));
    keys.key(&mut thermostat.screen, Key::Next);
    assert_eq!(thermostat.screen.focused(), Some(thermostat.modes));
    // A disabled button takes no press, and a click on Eco focuses it.
    thermostat.screen.layout();
    let plus = thermostat.centre_of(thermostat.plus);
    assert_eq!(thermostat.screen.hit_test(plus), None);
    let eco = thermostat.screen.widget(thermostat.eco).area();
    thermostat
        .screen
        .pointer(Point::new(eco.x + 5, eco.y + eco.h / 2), true);
    thermostat
        .screen
        .pointer(Point::new(eco.x + 5, eco.y + eco.h / 2), false);
    assert_eq!(thermostat.screen.focused(), Some(thermostat.eco));
    assert_eq!(thermostat.screen.checked(thermostat.eco), Some(true));
    let keys = &thermostat.keys;
    keys.key(&mut thermostat.screen, Key::Prev);
    assert_eq!(thermostat.screen.focused(), Some(thermostat.modes));
}

#[test]
fn a_widget_disabled_while_it_has_focus_takes_no_keys() {
    let mut thermostat = Thermostat::new(Theme::LIGHT).unwrap();
    thermostat.screen.focus(Some(thermostat.slider));
    thermostat.screen.set_disabled(thermostat.slider, true);
    thermostat.screen.key(Key::Right);
    assert_eq!(thermostat.screen.value(thermostat.slider), Some(220));
    thermostat.screen.set_disabled(thermostat.slider, false);
    thermostat.screen.key(Key::Right);
    assert_eq!(thermostat.screen.value(thermostat.slider), Some(225));
}

#[test]
fn the_topmost_of_two_that_overlap_takes_the_press() {
    use crate::layout::{Place, Size};
    use crate::screen::Event;
    use crate::widget::Kind;
    let mut screen: Screen<4> = Screen::new(320, 240, Theme::LIGHT);
    let under = screen
        .add(
            Kind::button("under"),
            None,
            Place::at(10, 10, Size::Px(100), Size::Px(40)),
        )
        .unwrap();
    let over = screen
        .add(
            Kind::button("over"),
            None,
            Place::at(50, 20, Size::Px(100), Size::Px(40)),
        )
        .unwrap();
    screen.layout();
    assert_eq!(screen.hit_test(Point::new(60, 30)), Some(over));
    assert_eq!(screen.hit_test(Point::new(20, 15)), Some(under));
    screen.pointer(Point::new(60, 30), true);
    screen.pointer(Point::new(60, 30), false);
    let mut clicked = None;
    while let Some((id, event)) = screen.next_event() {
        if event == Event::Clicked {
            clicked = Some(id);
        }
    }
    assert_eq!(clicked, Some(over));
}

#[test]
fn a_press_that_slides_off_its_button_is_no_click() {
    let mut thermostat = Thermostat::new(Theme::LIGHT).unwrap();
    thermostat.screen.layout();
    let plus = thermostat.centre_of(thermostat.plus);
    thermostat.screen.pointer(plus, true);
    thermostat.screen.pointer(Point::new(plus.x, plus.y + 100), true);
    assert!(!thermostat.screen.widget(thermostat.plus).state().pressed);
    thermostat.screen.pointer(Point::new(plus.x, plus.y + 100), false);
    assert_eq!(thermostat.next_change(), None);
    // While one held on the slider drags it, even off it.
    let slider = thermostat.screen.widget(thermostat.slider).area();
    thermostat
        .screen
        .pointer(Point::new(slider.x + slider.w / 2, slider.y + 5), true);
    thermostat
        .screen
        .pointer(Point::new(slider.right() + 50, slider.y - 30), true);
    thermostat
        .screen
        .pointer(Point::new(slider.right() + 50, slider.y - 30), false);
    let mut last = None;
    while let Some(change) = thermostat.next_change() {
        last = Some(change);
    }
    assert_eq!(last, Some(Change::Setpoint(300)));
}

#[test]
fn layout_in_a_row_shares_out_what_is_left() {
    use crate::layout::{Align, Flex, Place, Size};
    use crate::widget::Kind;
    let mut screen: Screen<8> = Screen::new(320, 240, Theme::LIGHT);
    let row = screen
        .add(Kind::Container, None, Place::at(0, 0, Size::Px(212), Size::Px(50)))
        .unwrap();
    screen.set_flex(row, Flex::row().gap(4).cross(Align::Stretch));
    let fixed = screen
        .add(Kind::Container, Some(row), Place::sized(Size::Px(40), Size::Px(10)))
        .unwrap();
    let one = screen
        .add(Kind::Container, Some(row), Place::sized(Size::Grow(1), Size::Content))
        .unwrap();
    let two = screen
        .add(Kind::Container, Some(row), Place::sized(Size::Grow(2), Size::Content))
        .unwrap();
    screen.layout();
    // 200 inside the padding, 40 fixed and two gaps leave 152, shared one to two.
    assert_eq!(screen.widget(fixed).area(), Rect::new(6, 6, 40, 10));
    assert_eq!(screen.widget(one).area(), Rect::new(50, 6, 50, 38));
    assert_eq!(screen.widget(two).area(), Rect::new(104, 6, 102, 38));
    // Hidden, it takes no room.
    screen.set_hidden(fixed, true);
    screen.layout();
    assert_eq!(screen.widget(one).area().x, 6);
}

#[test]
fn an_animation_moves_by_the_tick() {
    use crate::anim::{Anim, Prop};
    use crate::layout::{Place, Size};
    use crate::widget::Kind;
    let mut screen: Screen<4> = Screen::new(320, 240, Theme::LIGHT);
    let bar = screen
        .add(Kind::bar(0, 100, 0), None, Place::at(0, 0, Size::Px(100), Size::Px(10)))
        .unwrap();
    let dot = screen
        .add(Kind::Container, None, Place::at(0, 50, Size::Px(10), Size::Px(10)))
        .unwrap();
    screen
        .animate(Anim::new(bar.index() as u8, Prop::Value, 0, 100, 1000))
        .unwrap();
    screen
        .animate(Anim::new(dot.index() as u8, Prop::X, 0, 200, 100))
        .unwrap();
    screen.tick(5000);
    screen.tick(5500);
    assert_eq!(screen.value(bar), Some(50));
    screen.layout();
    assert_eq!(screen.widget(dot).area().x, 200);
    assert!(screen.is_animating());
    screen.tick(6000);
    assert_eq!(screen.value(bar), Some(100));
    assert!(!screen.is_animating());
}

#[test]
fn the_round_trip_through_a_ppm_keeps_everything() {
    let rgb: Vec<u8> = (0..2 * 3 * 3).map(|i| i as u8).collect();
    let bytes = ppm(2, 3, &rgb);
    assert_eq!(read_ppm(&bytes), (2, 3, rgb));
    let _ = Input::Key(Key::Esc);
}
