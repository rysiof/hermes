//! One program, built both ways. Its output has to be exactly `roundtrip_expected.txt`, either as
//! the image prints it or as `tools/log_decode` turns its binary stream back into text. So what the
//! tool prints is checked against what Rust itself prints, for every format it claims to know.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicBool, Ordering::SeqCst};
use hermes::domain::MemDomain;
use hermes::{irq, log, log_debug, log_error, log_info, log_warn, time};

hermes::log_module!(roundtrip, Debug);

mod elsewhere {
    hermes::log_module!(elsewhere, Debug);

    pub fn say(value: u32) {
        hermes::log_warn!("from another module: {}", value);
    }
}

static HANDLED: AtomicBool = AtomicBool::new(false);

fn on_soft() {
    log_info!("from an interrupt: {} {:x}", 7u8, 0xabcdu32);
    HANDLED.store(true, SeqCst);
}

static DOMAIN: MemDomain = MemDomain::new();

fn in_user_mode() {
    let _ = hermes_user::ulog_warn!("user_app", "from user mode: {:>4}|{}", 12, "text");
    let _ = hermes_user::ulog_debug!("user_app", "control chars\ngone");
}

hermes::user_thread!(USER, stack = 8192, domain = &DOMAIN, priority = 10, in_user_mode);

fn levels_and_modules() {
    log_error!("an error");
    log_warn!("a warning");
    log_info!("information");
    log_debug!("debugging");
    elsewhere::say(5);
    log::flush();
}

fn integers_at_their_limits() {
    log_info!("u8 {} {}", u8::MIN, u8::MAX);
    log_info!("u16 {}", u16::MAX);
    log_info!("u32 {}", u32::MAX);
    log_info!("u64 {}", u64::MAX);
    log_info!("usize {}", 12345usize);
    log_info!("i8 {} {}", i8::MIN, i8::MAX);
    log_info!("i16 {} {}", i16::MIN, i16::MAX);
    log_info!("i32 {} {}", i32::MIN, i32::MAX);
    log_info!("i64 {} {}", i64::MIN, i64::MAX);
    log_info!("isize {}", -5isize);
    log::flush();
}

fn radixes() {
    log_info!("{:x} {:X} {:b} {:o}", 255u32, 255u32, 5u8, 8u16);
    log_info!("{:#x} {:#X} {:#b} {:#o}", 255u32, 255u32, 5u8, 8u16);
    log_info!("{:x} {:x} {:x} {:x}", -1i8, -1i16, -1i32, -1i64);
    log_info!("{:b} {:o}", -2i8, -2i8);
    log_info!("{:#x} {:#b}", -1i8, -1i8);
    log::flush();
}

fn widths_fills_and_signs() {
    log_info!("[{:5}] [{:<5}] [{:^5}] [{:>5}]", 42u8, 42u8, 42u8, 42u8);
    log_info!("[{:*<5}] [{:*^5}] [{:*>5}] [{:*^6}]", 42u8, 42u8, 42u8, 42u8);
    log_info!("[{:05}] [{:05}] [{:<05}]", 42u8, -42i8, 42u8);
    log_info!("[{:08x}] [{:#010x}] [{:#06b}]", 255u32, 255u32, 5u8);
    log_info!("[{:+}] [{:+}] [{:+05}] [{:+x}]", 42u8, -42i8, 42u8, 255u32);
    log_info!("[{:1}] [{:2}]", 12345u32, 12345u32);
    log::flush();
}

fn the_other_types() {
    log_info!("{} {}", true, false);
    log_info!("[{:6}] [{:>6}] [{:^6}] [{:?}]", true, true, false, true);
    log_info!("{} [{:3}] [{:>3}] [{:?}] [{:?}] [{:?}]", 'x', 'y', 'z', 'q', '\'', '\n');
    log_info!("{} [{:5}] [{:>5}] [{:^5}] [{:-<5}]", "str", "ab", "ab", "ab", "ab");
    log_info!("[{:05}] [{:1}]", "ab", "abc");
    log_info!("{:?} {:?} {:?}", "plain", "it's \"quoted\"\n\t\\", "\u{1}");
    log_info!("ünïcödé {} {}", "ünï", 'é');
    let runtime = hermes::thread::current_priority();
    log_info!(
        "a value from a variable, a reference and a block: {} {} {}",
        runtime,
        &runtime,
        { runtime + 1 }
    );
    let text = "a string that isn't a constant";
    log_info!("{}", &text[2..8]);
    log::flush();
}

fn braces_and_nothing() {
    log_info!("");
    log_info!("no arguments at all");
    log_info!("{{}} and {{{}}} and }}{{", 1u8);
    log::flush();
}

fn from_elsewhere() {
    // Only the interrupt logs while this waits, so where its line goes is certain.
    irq::connect(irq::SOFT_LINE, 1, on_soft).unwrap();
    irq::raise_soft();
    let deadline = time::now() + 5000;
    while !HANDLED.load(SeqCst) {
        assert!(time::now() < deadline);
        core::hint::spin_loop();
    }
    irq::disconnect(irq::SOFT_LINE);
    log::flush();
    USER.start();
    USER.join();
    assert!(matches!(USER.end(), Some(hermes::thread::ThreadEnd::Exited(0))));
    log::flush();
}

fn runtime_filtering_shows_in_what_comes_out() {
    log::set_level("roundtrip", log::Threshold::Warn);
    log_info!("filtered out, and must not appear");
    log_warn!("still here");
    log::set_level("roundtrip", log::Threshold::Debug);
    log_debug!("and back");
    log::flush();
}

// One case, because cases aren't run in the order they're written, and the order is compared.
hermes::ktest! {
    fn everything_comes_out_as_expected() {
        levels_and_modules();
        integers_at_their_limits();
        radixes();
        widths_fills_and_signs();
        the_other_types();
        braces_and_nothing();
        from_elsewhere();
        runtime_filtering_shows_in_what_comes_out();
    }
}

hermes::ktest_main!("roundtrip");
