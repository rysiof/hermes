//! The shell on the console, with commands of the sample's own beside the kernel's: a thermostat
//! with a target to set and a control loop to step through, and `exit` to end the image.
//!
//!     bazel run //samples/shell:shell_qemu_riscv64
//!
//! Then type `help`, `thermo show`, `thermo set 23`, `thermo step 4` or `exit`. Tab completes, and
//! the arrows go back through what's been typed.
#![no_std]
#![no_main]

use core::fmt::Write;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering::SeqCst};
use hermes::shell::{Shell, parse_u32};
use hermes::sync::Semaphore;
use hermes::time::Timeout;
use hermes::{ExitCode, println};

const LOWEST: u32 = 5;
const HIGHEST: u32 = 30;
const MOST_STEPS: u32 = 20;

static TARGET: AtomicU32 = AtomicU32::new(21);
static TEMPERATURE: AtomicU32 = AtomicU32::new(18);
static HEATING: AtomicBool = AtomicBool::new(false);
static STEPS: AtomicU32 = AtomicU32::new(0);

static DONE: Semaphore = Semaphore::new(0, 1);

/// What a command reports when writing fails, which the shell prints as a number.
const WRITE_FAILED: i32 = -1;
const OUT_OF_RANGE: i32 = 2;

hermes::shell_group!("thermo", help = "The thermostat");

fn show(shell: &mut Shell, _args: &[&str]) -> Result<(), i32> {
    writeln!(
        shell,
        "{} C, target {} C, heater {}, {} steps so far",
        TEMPERATURE.load(SeqCst),
        TARGET.load(SeqCst),
        if HEATING.load(SeqCst) { "on" } else { "off" },
        STEPS.load(SeqCst)
    )
    .map_err(|_| WRITE_FAILED)
}

hermes::shell_cmd!("thermo show", help = "Says how it stands", handler = show);

fn set(shell: &mut Shell, args: &[&str]) -> Result<(), i32> {
    match parse_u32(args[0]) {
        Some(target @ LOWEST..=HIGHEST) => {
            TARGET.store(target, SeqCst);
            writeln!(shell, "target now {} C", target).map_err(|_| WRITE_FAILED)
        }
        _ => {
            writeln!(shell, "a target is {} to {} C", LOWEST, HIGHEST).map_err(|_| WRITE_FAILED)?;
            Err(OUT_OF_RANGE)
        }
    }
}

hermes::shell_cmd!(
    "thermo set",
    usage = "<celsius>",
    args = 1..=1,
    help = "Sets the target",
    handler = set
);

/// One turn of the control loop: the heater goes on below the target and off at it, and the room
/// warms by a degree with it on and cools by one with it off.
fn control() -> (u32, bool) {
    let temperature = TEMPERATURE.load(SeqCst);
    let heating = temperature < TARGET.load(SeqCst);
    let next = if heating {
        temperature + 1
    } else {
        temperature.saturating_sub(1)
    };
    HEATING.store(heating, SeqCst);
    TEMPERATURE.store(next, SeqCst);
    STEPS.store(STEPS.load(SeqCst) + 1, SeqCst);
    (next, heating)
}

fn step(shell: &mut Shell, args: &[&str]) -> Result<(), i32> {
    let count = match args.first().map(|text| parse_u32(text)) {
        None => 1,
        Some(Some(count @ 1..=MOST_STEPS)) => count,
        Some(_) => {
            writeln!(shell, "a count is 1 to {}", MOST_STEPS).map_err(|_| WRITE_FAILED)?;
            return Err(OUT_OF_RANGE);
        }
    };
    for _ in 0..count {
        let (temperature, heating) = control();
        writeln!(
            shell,
            "{:>2} C  {}",
            temperature,
            if heating { "heating" } else { "idle" }
        )
        .map_err(|_| WRITE_FAILED)?;
    }
    Ok(())
}

hermes::shell_cmd!(
    "thermo step",
    usage = "[count]",
    args = 0..=1,
    help = "Runs the control loop, up to 20 times",
    handler = step
);

fn exit(_shell: &mut Shell, _args: &[&str]) -> Result<(), i32> {
    DONE.give();
    Ok(())
}

hermes::shell_cmd!("exit", help = "Ends the sample", handler = exit);

fn entry() {
    println!("Hermes shell sample: try `help`, and `exit` to end it");
    // The shell has its own thread. This one only waits for `exit`.
    DONE.take(Timeout::Forever).unwrap();
    println!("bye");
    hermes::exit(ExitCode::Success);
}

hermes::main!(entry);
