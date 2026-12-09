//! The GUI on QEMU's displays: the thermostat drawn through `hermes::gui` and held, by QEMU's own `screendump`, to the
//! golden images the host draws, pixel for pixel; then used, by QMP's `input-send-event` on a virtio tablet and
//! keyboard, as `hermes_gui`'s golden test uses it, and held to the reference again.
#![no_std]
#![no_main]

use core::cell::UnsafeCell;
use hermes::gui::scenes::{Change, MODES, Thermostat};
use hermes::gui::{self, Calibration, ColorFormat, Display, Indev, Point, Theme};
use hermes::println;

const WIDTH: i32 = 320;
const HEIGHT: i32 = 240;

/// For the bench to write how many pixels differed in.
struct Answer(UnsafeCell<[u8; 4]>);
// SAFETY: only the test thread and the bench touch it, one after the other.
unsafe impl Sync for Answer {}
static ANSWER: Answer = Answer(UnsafeCell::new([0xff; 4]));

/// How many pixels of QEMU's screen differ from the reference of this name.
fn differences(name: &str) -> u32 {
    let address = ANSWER.0.get();
    hermes::test::bench("golden", format_args!("{:#x} {}", address as usize, name));
    // SAFETY: the bench has finished, and as a read of memory it may have changed, it's volatile.
    u32::from_le_bytes(unsafe { address.read_volatile() })
}

fn display() -> Display {
    Display::get("display_bochs")
        .or_else(|| Display::get("ramfb0"))
        .or_else(|| Display::get("screen0"))
        .expect("it should have a display")
}

/// The references' names end in the format QEMU's screen holds the pixels in.
fn suffix(display: &Display) -> &'static str {
    match display.format() {
        ColorFormat::Rgb565 => "565",
        _ => "888",
    }
}

struct Rig {
    display: Display,
    thermostat: Thermostat,
    tablet: Indev,
    keyboard: Indev,
}

impl Rig {
    fn new() -> Self {
        let calibration = Calibration::qemu(WIDTH, HEIGHT);
        Rig {
            display: display(),
            thermostat: Thermostat::new(Theme::DARK).unwrap(),
            tablet: Indev::get("input0", calibration).expect("a tablet"),
            keyboard: Indev::get("input1", calibration).expect("a keyboard"),
        }
    }

    /// Input in, changes out, animations to now, and what's dirty drawn.
    fn step(&mut self, changes: &mut [Option<Change>; 8], seen: &mut usize) {
        let thermostat = &mut self.thermostat;
        for device in [&mut self.tablet, &mut self.keyboard] {
            device.poll(|input| {
                let keys = &thermostat.keys;
                keys.input(&mut thermostat.screen, input);
            });
        }
        while let Some(change) = thermostat.next_change() {
            println!("change: {:?}", change);
            changes[*seen] = Some(change);
            *seen += 1;
        }
        gui::refresh(&self.display, &mut thermostat.screen).unwrap();
    }

    /// Steps until `done`, or panics after a few seconds.
    fn until(&mut self, changes: &mut [Option<Change>; 8], seen: &mut usize, done: impl Fn(&Self, usize) -> bool) {
        let deadline = hermes::time::uptime_millis() + 5000;
        while !done(self, *seen) {
            assert!(
                hermes::time::uptime_millis() < deadline,
                "the GUI never got there: {} changes",
                *seen
            );
            self.step(changes, seen);
            hermes::thread::sleep(5);
        }
        self.step(changes, seen);
    }

    fn settled(&self, _: usize) -> bool {
        !self.thermostat.screen.is_animating() && self.thermostat.screen.dirty().is_empty()
    }
}

/// Where QMP's absolute axis is for the middle of a pixel: QEMU's axes run from 0 to 0x7fff over the whole screen
/// (`INPUT_EVENT_ABS_MAX`), worked out here rather than by `Calibration`, which is what's under test.
fn axis(pixel: i32, pixels: i32) -> i32 {
    (2 * pixel + 1) * 0x8000 / (2 * pixels)
}

/// A touch of the tablet at a pixel, and its release, by QMP.
fn touch(at: Point) {
    let (x, y) = (axis(at.x, WIDTH), axis(at.y, HEIGHT));
    hermes::test::bench(
        "qmp",
        format_args!(
            r#"{{"execute": "input-send-event", "arguments": {{"events": [{{"type": "abs", "data": {{"axis": "x", "value": {x}}}}}, {{"type": "abs", "data": {{"axis": "y", "value": {y}}}}}, {{"type": "btn", "data": {{"down": true, "button": "left"}}}}]}}}}"#
        ),
    );
    hermes::test::bench(
        "qmp",
        format_args!(
            r#"{{"execute": "input-send-event", "arguments": {{"events": [{{"type": "btn", "data": {{"down": false, "button": "left"}}}}]}}}}"#
        ),
    );
}

/// A key pressed and let go, by QMP, by its QEMU name.
fn key(qcode: &str) {
    for down in [true, false] {
        hermes::test::bench(
            "qmp",
            format_args!(
                r#"{{"execute": "input-send-event", "arguments": {{"events": [{{"type": "key", "data": {{"down": {down}, "key": {{"type": "qcode", "data": "{qcode}"}}}}}}]}}}}"#
            ),
        );
    }
}

hermes::ktest! {
    fn the_display_is_the_screens_size() {
        assert_eq!(display().size(), (WIDTH, HEIGHT));
    }

    fn the_screen_is_drawn_in_strips_through_the_kernels_buffer() {
        let display = display();
        let mut screen = hermes::gui::scenes::widgets(Theme::LIGHT).unwrap();
        let strips = display.draw(&mut screen).unwrap();
        // 20 KiB is less than a screenful in either format.
        assert!(strips > 1, "{strips}");
        assert!(screen.dirty().is_empty());
        // And nothing more when nothing's changed.
        assert_eq!(display.draw(&mut screen), Ok(0));
    }

    fn the_thermostat_is_what_the_host_draws_before_and_after_its_user() {
        let mut rig = Rig::new();
        let mut changes = [None; 8];
        let mut seen = 0;
        rig.until(&mut changes, &mut seen, Rig::settled);
        let suffix = suffix(&rig.display);
        let mut name = hermes::gui::Text::EMPTY;
        let _ = core::fmt::Write::write_fmt(&mut name, format_args!("thermostat_{suffix}"));
        assert_eq!(differences(name.as_str()), 0);

        // As `operate` in hermes_gui's golden test: + twice, Cool, Eco, then three Tabs to the slider and a Right.
        let t = &rig.thermostat;
        let (plus, cool) = (t.centre_of(t.plus), t.mode_at(1));
        let eco = Point::new(t.screen.widget(t.eco).area().x + 6, t.centre_of(t.eco).y);
        for (target, count) in [(plus, 1), (plus, 2), (cool, 3), (eco, 4)] {
            touch(target);
            rig.until(&mut changes, &mut seen, |_, seen| seen >= count);
        }
        for qcode in ["tab", "tab", "tab", "right"] {
            key(qcode);
        }
        rig.until(&mut changes, &mut seen, |_, seen| seen >= 5);
        assert_eq!(
            changes[..seen],
            [
                Some(Change::Setpoint(225)),
                Some(Change::Setpoint(230)),
                Some(Change::Mode(MODES[1])),
                Some(Change::Eco(true)),
                Some(Change::Setpoint(235)),
            ]
        );
        assert_eq!(rig.thermostat.screen.focused(), Some(rig.thermostat.slider));
        rig.until(&mut changes, &mut seen, Rig::settled);
        name.clear();
        let _ = core::fmt::Write::write_fmt(&mut name, format_args!("thermostat_after_{suffix}"));
        assert_eq!(differences(name.as_str()), 0);
    }
}

hermes::ktest_main!("gui");
