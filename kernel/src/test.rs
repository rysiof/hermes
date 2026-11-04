//! The in-image half of the test harness. `tools/qemu_runner` is the other half.
//!
//! Tests register in a linker section, because stable Rust has no custom test
//! framework:
//!
//! ```ignore
//! hermes::ktest! { fn adds() { assert_eq!(1 + 1, 2); } }
//! hermes::ktest_main!("my_suite");
//! ```

use crate::{Arch, Cpu, ExitCode, println};
use core::sync::atomic::{AtomicBool, Ordering};

pub struct TestCase {
    pub name: &'static str,
    pub run: fn(),
}

/// A host link only defines a section's bounds if the section exists, so there's always
/// one case, which `run` skips.
#[used]
#[unsafe(link_section = "hermes_ktests")]
static SENTINEL: TestCase = TestCase { name: "", run: || {} };

unsafe extern "C" {
    // Only the addresses matter, so the type is an opaque placeholder.
    static __start_hermes_ktests: u8;
    static __stop_hermes_ktests: u8;
}

static IN_TEST: AtomicBool = AtomicBool::new(false);

fn all_cases() -> &'static [TestCase] {
    // SAFETY: the linker script brackets the section holding only `TestCase`
    // records placed by `ktest!`.
    unsafe {
        let start = (&raw const __start_hermes_ktests).cast::<TestCase>();
        let end = (&raw const __stop_hermes_ktests).cast::<TestCase>();
        core::slice::from_raw_parts(start, end.offset_from(start) as usize)
    }
}

static BENCH_ACK: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

/// How many times to look for the bench's answer, before deciding it isn't coming. It's a process on
/// the host, on a busy machine, with a serial port between it and here.
const BENCH_POLLS: u32 = 2_000_000_000;

/// Asks the test bench for something the image can't do by itself, and waits until that's been done:
/// `hermes_test(bench = True)`. `interface` is `"qtest"` or `"monitor"`, for QEMU's protocols of those
/// names, and it spins rather than sleeps, so that it works anywhere, including with a bus held.
pub fn bench(interface: &str, command: core::fmt::Arguments) {
    let before = BENCH_ACK.load(Ordering::Acquire);
    println!(
        "HERMES-BENCH {:#x} {} {}",
        (&raw const BENCH_ACK) as usize,
        interface,
        command
    );
    for _ in 0..BENCH_POLLS {
        if BENCH_ACK.load(Ordering::Acquire) != before {
            return;
        }
        core::hint::spin_loop();
    }
    panic!("the test bench never answered");
}

/// As `bench`, for an image that has to run as well with no bench, as a sample does under `bazel run`: waits at most
/// `ms` milliseconds of the kernel's clock, and says whether the bench answered.
pub fn bench_within(ms: u64, interface: &str, command: core::fmt::Arguments) -> bool {
    let before = BENCH_ACK.load(Ordering::Acquire);
    println!(
        "HERMES-BENCH {:#x} {} {}",
        (&raw const BENCH_ACK) as usize,
        interface,
        command
    );
    let deadline = crate::time::uptime_millis() + ms;
    while crate::time::uptime_millis() < deadline {
        if BENCH_ACK.load(Ordering::Acquire) != before {
            return true;
        }
        core::hint::spin_loop();
    }
    false
}

#[doc(hidden)]
pub fn in_test() -> bool {
    IN_TEST.load(Ordering::Relaxed)
}

static mut CURRENT: &str = "<none>";

#[doc(hidden)]
pub fn on_panic(info: &core::panic::PanicInfo) {
    // SAFETY: the harness runs cases one at a time and CURRENT is only written
    // between them.
    let name = unsafe { CURRENT };
    match info.location() {
        Some(l) => println!(
            "HERMES-CASE name={} result=FAIL file={} line={}",
            name,
            l.file(),
            l.line()
        ),
        None => println!("HERMES-CASE name={} result=FAIL", name),
    }
}

/// Runs every registered test, reports through the console, and ends the image.
///
/// A panic ends the image at the failing case: the runner then sees a missing
/// HERMES-TEST-END and a case count mismatch, both of which fail the run.
pub fn run(suite: &str) -> ! {
    let cases = || all_cases().iter().filter(|c| !c.name.is_empty());
    let count = cases().count();
    println!("HERMES-TEST-BEGIN suite={} cases={}", suite, count);
    IN_TEST.store(true, Ordering::Relaxed);
    for case in cases() {
        // SAFETY: nothing reads CURRENT concurrently; see on_panic.
        unsafe { CURRENT = case.name };
        (case.run)();
        println!("HERMES-CASE name={} result=PASS", case.name);
    }
    // Whatever the tests logged goes out before the image ends.
    #[cfg(CONFIG_LOG)]
    crate::log::flush();
    println!("HERMES-TEST-END passed={} failed=0 skipped=0", count);
    crate::console::drain();
    Cpu::exit(ExitCode::Success)
}

/// Starts a run reported by hand rather than by [`run`], for tests that span more than one boot of
/// the machine, or that don't end by exiting. Call this once, on the first boot.
pub fn begin(suite: &str, cases: usize) {
    println!("HERMES-TEST-BEGIN suite={} cases={}", suite, cases);
    resume();
}

/// Makes a panic report a failure on later boots of a run started by [`begin`], as what that set
/// went with the reset.
pub fn resume() {
    IN_TEST.store(true, Ordering::Relaxed);
}

/// Runs and reports one case of a run started by [`begin`].
pub fn case(name: &'static str, run: impl FnOnce()) {
    // SAFETY: nothing reads CURRENT concurrently; see on_panic.
    unsafe { CURRENT = name };
    run();
    println!("HERMES-CASE name={} result=PASS", name);
}

/// Reports the end of a run started by [`begin`]. Whatever happens next decides the exit status.
pub fn finish(passed: usize) {
    println!("HERMES-TEST-END passed={} failed=0 skipped=0", passed);
}

/// Declares a test case.
#[macro_export]
macro_rules! ktest {
    ($(fn $name:ident() $body:block)+) => {
        $(
            fn $name() $body

            const _: () = {
                #[used]
                #[unsafe(link_section = "hermes_ktests")]
                static CASE: $crate::test::TestCase = $crate::test::TestCase {
                    name: core::stringify!($name),
                    run: $name,
                };
            };
        )+
    };
}

/// Declares the entry point of a test image.
#[macro_export]
macro_rules! ktest_main {
    ($suite:literal) => {
        fn __hermes_test_entry() {
            $crate::test::run($suite)
        }
        $crate::main!(__hermes_test_entry);
    };
}
