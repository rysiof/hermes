//! A thermostat's HMI: the room's temperature and its history, a setpoint set by buttons, a slider or keys, a mode
//! from a list, an eco setting, and the heater's power, which moves to where it should be by an animation, all on
//! `hermes::gui`. It's drawn on QEMU's bochs-display or virtio's GPU, and driven by a virtio tablet and keyboard.
//!
//! Under its test, the bench is its operator: it presses + twice, chooses Cool and Eco, and tabs to the slider and
//! nudges it, by QMP's `input-send-event`, and QEMU's screen is held to the golden images the host draws, before and
//! after. Run by hand there's no bench: it waits five seconds for one at each check, and then warms the room. An
//! image's arguments go to QEMU, and it needs the devices:
//!
//!     bazel run //samples/thermostat:thermostat_qemu_arm64 -- \
//!         -device bochs-display -device virtio-tablet-pci -device virtio-keyboard-pci
#![no_std]
#![no_main]

use core::cell::UnsafeCell;
use core::fmt::Write;
use hermes::gui::scenes::{Change, Thermostat};
use hermes::gui::{self, Calibration, ColorFormat, Display, Indev, Point, Text, Theme};
use hermes::{ExitCode, println};

/// For the bench to write in.
struct Answer(UnsafeCell<[u8; 4]>);
// SAFETY: only this thread and the bench touch it, one after the other.
unsafe impl Sync for Answer {}
static ANSWER: Answer = Answer(UnsafeCell::new([0xff; 4]));

/// How long to wait for the bench before deciding there isn't one.
const BENCH_MS: u64 = 5_000;

struct Hmi {
    display: Display,
    thermostat: Thermostat,
    inputs: [Option<Indev>; 2],
    bench: bool,
}

impl Hmi {
    /// Input in, what changed said, animations to now, and what's dirty drawn.
    fn step(&mut self) -> usize {
        let thermostat = &mut self.thermostat;
        for device in self.inputs.iter_mut().flatten() {
            device.poll(|input| {
                let keys = &thermostat.keys;
                keys.input(&mut thermostat.screen, input);
            });
        }
        let mut changes = 0;
        while let Some(change) = thermostat.next_change() {
            changes += 1;
            match change {
                Change::Setpoint(tenths) => println!("setpoint {}.{} C", tenths / 10, tenths % 10),
                Change::Mode(mode) => println!("mode {}", mode),
                Change::Eco(on) => println!("eco {}", if on { "on" } else { "off" }),
            }
        }
        gui::refresh(&self.display, &mut thermostat.screen).expect("the display should take it");
        changes
    }

    /// Steps until `count` changes have come, or the screen has settled if that's 0, for at most two seconds.
    fn run(&mut self, count: usize) {
        let deadline = hermes::time::uptime_millis() + 2000;
        let mut seen = 0;
        while hermes::time::uptime_millis() < deadline {
            seen += self.step();
            let screen = &self.thermostat.screen;
            if seen >= count && !screen.is_animating() && screen.dirty().is_empty() {
                return;
            }
            hermes::thread::sleep(5);
        }
    }

    /// Asks the bench to hold QEMU's screen to the host's reference of this name.
    fn check_screen(&mut self, name: &str) {
        let address = ANSWER.0.get();
        self.bench = hermes::test::bench_within(BENCH_MS, "golden", format_args!("{:#x} {}", address as usize, name));
        if !self.bench {
            println!("screen: no bench to compare it");
            return;
        }
        // SAFETY: the bench has finished, and as a read of memory it may have changed, it's volatile.
        let differ = u32::from_le_bytes(unsafe { address.read_volatile() });
        println!("screen: {} pixels differ from {}", differ, name);
    }

    /// The bench, as the operator: a touch, or a key, by QMP.
    fn operate(&self, events: core::fmt::Arguments) {
        if self.bench {
            hermes::test::bench_within(
                BENCH_MS,
                "qmp",
                format_args!(r#"{{"execute": "input-send-event", "arguments": {{"events": [{events}]}}}}"#),
            );
        }
    }

    fn touch(&mut self, at: Point, changes: usize) {
        let calibration = Calibration::qemu(320, 240);
        let x = Calibration::axis_for(at.x, calibration.x_range, 320);
        let y = Calibration::axis_for(at.y, calibration.y_range, 240);
        self.operate(format_args!(
            r#"{{"type": "abs", "data": {{"axis": "x", "value": {x}}}}}, {{"type": "abs", "data": {{"axis": "y", "value": {y}}}}}, {{"type": "btn", "data": {{"down": true, "button": "left"}}}}"#
        ));
        self.operate(format_args!(
            r#"{{"type": "btn", "data": {{"down": false, "button": "left"}}}}"#
        ));
        self.run(changes);
    }

    fn key(&mut self, qcode: &str, changes: usize) {
        for down in [true, false] {
            self.operate(format_args!(
                r#"{{"type": "key", "data": {{"down": {down}, "key": {{"type": "qcode", "data": "{qcode}"}}}}}}"#
            ));
        }
        self.run(changes);
    }
}

fn entry() {
    let display = Display::get("display_bochs")
        .or_else(|| Display::get("screen0"))
        .expect("a display");
    let (width, height) = display.size();
    let calibration = Calibration::qemu(width, height);
    let inputs = [Indev::get("input0", calibration), Indev::get("input1", calibration)];
    let (format, suffix) = match display.format() {
        ColorFormat::Rgb565 => ("RGB565", "565"),
        _ => ("XRGB8888", "888"),
    };
    println!(
        "Hermes thermostat sample: {}x{} in {}, {} input devices",
        width,
        height,
        format,
        inputs.iter().flatten().count()
    );
    let mut hmi = Hmi {
        display,
        thermostat: Thermostat::new(Theme::DARK).expect("room for its widgets"),
        inputs,
        bench: false,
    };
    hmi.run(0);
    let mut name = Text::EMPTY;
    let _ = write!(name, "thermostat_{suffix}");
    hmi.check_screen(name.as_str());

    let t = &hmi.thermostat;
    let (plus, cool) = (t.centre_of(t.plus), t.mode_at(1));
    let eco = Point::new(t.screen.widget(t.eco).area().x + 6, t.centre_of(t.eco).y);
    for target in [plus, plus, cool, eco] {
        hmi.touch(target, 1);
    }
    for (qcode, changes) in [("tab", 0), ("tab", 0), ("tab", 0), ("right", 1)] {
        hmi.key(qcode, changes);
    }
    hmi.run(0);
    name.clear();
    let _ = write!(name, "thermostat_after_{suffix}");
    hmi.check_screen(name.as_str());

    // Back to heating, and the room warms by what the heater gives it, a reading every 100 ms.
    hmi.thermostat.set_mode(0);
    for minute in 1..=12 {
        let t = &mut hmi.thermostat;
        let room = t.room + (t.power_wanted() + 14) / 15;
        t.reading(room);
        hmi.run(0);
        if minute % 4 == 0 {
            let t = &hmi.thermostat;
            println!(
                "room {}.{} C, heater at {}%",
                t.room / 10,
                t.room % 10,
                t.power_wanted()
            );
        }
        hermes::thread::sleep(100);
    }
    println!("done");
    hermes::exit(ExitCode::Success);
}

hermes::main!(entry);
