//! Logging from user mode: hostile pointers, floods, and modules loaded into their own domains.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering::SeqCst};
use hermes::domain::{MemDomain, UserData};
use hermes::log::{self, Backend, Body, Level, Threshold};
use hermes::thread::{Thread, ThreadEnd, sleep};
use hermes::user::{self, Error, LogWrite};
use hermes::{loader, log_info, time};
use hermes_arch_api::syscall;

hermes::log_module!(user_test, Debug);

static KERNEL_DATA: [u8; 64] = [b'k'; 64];
/// Somewhere a domain can't read: not image data, and writable, unlike the above.
static KERNEL_RAM: AtomicU32 = AtomicU32::new(0);

/// A system call with whatever arguments, so as to skip what the library's types would refuse.
fn raw_log(message: &LogWrite) -> Result<usize, Error> {
    raw_log_at(message as *const LogWrite as usize)
}

fn raw_log_at(address: usize) -> Result<usize, Error> {
    // SAFETY: the kernel checks all it's given. That's what this is testing.
    Error::from_wire(unsafe { syscall(user::sys::LOG_WRITE, address, 0, 0, 0) })
}

fn message(level: usize, module: &[u8], text: &[u8]) -> LogWrite {
    LogWrite {
        level,
        module: module.as_ptr(),
        module_len: module.len(),
        text: text.as_ptr(),
        text_len: text.len(),
    }
}

static A: MemDomain = MemDomain::new();
static B: MemDomain = MemDomain::new();
static A_RESULT: UserData<AtomicUsize> = UserData::new(AtomicUsize::new(0));
static B_RESULT: UserData<AtomicUsize> = UserData::new(AtomicUsize::new(0));
static A_TAKEN: UserData<AtomicUsize> = UserData::new(AtomicUsize::new(0));
static A_TICKS: UserData<AtomicUsize> = UserData::new(AtomicUsize::new(0));

const ILLEGAL: usize = usize::MAX - 0xfff;
/// Cortex-M's image starts at address 0, so a null pointer is a pointer to something readable.
const NULL_IS_BAD: bool = cfg!(not(target_arch = "arm"));

/// Each of these has one thing wrong with it. Exits with how many got through.
fn hostile() {
    let mut failures = 0;
    let mut check = |ok: bool| {
        if !ok {
            failures += 1;
        }
    };
    let (module, text) = (b"m", b"t");
    let bad_address = Err(Error::BadAddress);
    let invalid = Err(Error::Invalid);

    // The structure itself.
    if NULL_IS_BAD {
        check(raw_log_at(0) == bad_address);
    }
    check(raw_log_at(ILLEGAL) == bad_address);
    check(raw_log_at(usize::MAX - 3) == bad_address);
    check(raw_log_at((&raw const KERNEL_RAM) as usize & !(align_of::<LogWrite>() - 1)) == bad_address);
    // Not aligned, though it would be in order otherwise.
    let aligned = message(3, module, text);
    check(raw_log_at((&raw const aligned) as usize + 1) == bad_address);

    // Levels.
    for level in [0, 5, 6, 255, usize::MAX] {
        check(raw_log(&message(level, module, text)) == invalid);
    }

    // The module name.
    check(raw_log(&message(3, b"", text)) == invalid);
    check(raw_log(&message(3, &[b'x'; 25], text)) == invalid);
    if NULL_IS_BAD {
        check(
            raw_log(&LogWrite {
                module: core::ptr::null(),
                ..message(3, module, text)
            }) == bad_address,
        );
    }
    check(
        raw_log(&LogWrite {
            module: ILLEGAL as *const u8,
            ..message(3, module, text)
        }) == bad_address,
    );
    check(
        raw_log(&LogWrite {
            module: (&raw const KERNEL_RAM).cast(),
            ..message(3, module, text)
        }) == bad_address,
    );
    // Huge lengths aren't a way past the check, whether they wrap around or not.
    check(
        raw_log(&LogWrite {
            module_len: usize::MAX,
            ..message(3, module, text)
        }) == invalid,
    );

    // The text.
    if NULL_IS_BAD {
        check(
            raw_log(&LogWrite {
                text: core::ptr::null(),
                ..message(3, module, text)
            }) == bad_address,
        );
    }
    check(
        raw_log(&LogWrite {
            text: ILLEGAL as *const u8,
            ..message(3, module, text)
        }) == bad_address,
    );
    check(
        raw_log(&LogWrite {
            text: (&raw const KERNEL_RAM).cast(),
            ..message(3, module, text)
        }) == bad_address,
    );
    check(
        raw_log(&LogWrite {
            text_len: usize::MAX,
            ..message(3, module, text)
        }) == bad_address,
    );
    check(
        raw_log(&LogWrite {
            text_len: usize::MAX - text.as_ptr() as usize + 2,
            ..message(3, module, text)
        }) == bad_address,
    );
    // Starts in the domain's memory, and runs on past the end of it.
    check(
        raw_log(&LogWrite {
            text_len: 512 * 1024 * 1024,
            ..message(3, module, text)
        }) == bad_address,
    );

    // Bad pointers are errors even when the message wouldn't have gone anywhere anyway.
    check(
        raw_log(&LogWrite {
            text: ILLEGAL as *const u8,
            ..message(4, module, text)
        }) == bad_address,
    );

    // Other system calls' numbers aren't disturbed, and this one's arguments are all it looks at.
    check(user::thread_id() != usize::MAX);
    user::exit(failures);
}

/// All right, but with content the kernel doesn't want to pass on as it is.
fn awkward() {
    let mut failures = 0;
    let mut check = |ok: bool| {
        if !ok {
            failures += 1;
        }
    };
    check(user::log(user::LogLevel::Warn, "awkward", b"new\nline \x1b[2J and \xff done") == Ok(true));
    check(user::log(user::LogLevel::Warn, "bad\nname", b"named") == Ok(true));
    // Empty text is a message. Anything very long is cut, not refused.
    check(user::log(user::LogLevel::Warn, "awkward", b"") == Ok(true));
    check(user::log(user::LogLevel::Warn, "awkward", &[b'y'; 4000]) == Ok(true));
    // Image data counts as readable, so that a message in a static can be logged.
    static RODATA: [u8; 6] = *b"static";
    check(user::log(user::LogLevel::Warn, "awkward", &RODATA) == Ok(true));
    user::exit(failures);
}

fn filtered() {
    let taken = user::log(user::LogLevel::Debug, "filtered", b"no");
    let kept = user::log(user::LogLevel::Error, "filtered", b"yes");
    user::exit(if taken == Ok(false) && kept == Ok(true) { 0 } else { 1 });
}

const FLOOD: usize = 5000;

/// As fast as it can. Only ever gets its allowance, and costs itself the rest.
fn flood() {
    let start = user::uptime_ticks();
    let mut taken = 0;
    for _ in 0..FLOOD {
        if user::log(user::LogLevel::Info, "flood", b"flooding") == Ok(true) {
            taken += 1;
        }
    }
    A_TICKS.store(user::uptime_ticks() - start, SeqCst);
    A_TAKEN.store(taken, SeqCst);
}

/// Another domain, with its allowance untouched by the flood.
fn neighbour() {
    let mut taken = 0;
    for _ in 0..hermes_config::LOG_USER_BURST {
        if user::log(user::LogLevel::Info, "neighbour", b"me too") == Ok(true) {
            taken += 1;
        }
    }
    B_RESULT.store(taken, SeqCst);
}

hermes::user_thread!(HOSTILE, stack = 8192, domain = &A, priority = 10, hostile);
hermes::user_thread!(AWKWARD, stack = 8192, domain = &A, priority = 10, awkward);
hermes::user_thread!(FILTERED, stack = 8192, domain = &A, priority = 10, filtered);
hermes::user_thread!(FLOODER, stack = 8192, domain = &A, priority = 20, flood);
hermes::user_thread!(NEIGHBOUR, stack = 8192, domain = &B, priority = 10, neighbour);

fn run(thread: &'static Thread) -> ThreadEnd {
    let _ = A.add_data(&A_RESULT);
    let _ = A.add_data(&A_TAKEN);
    let _ = A.add_data(&A_TICKS);
    let _ = B.add_data(&B_RESULT);
    thread.start();
    thread.join();
    thread.end().expect("the thread finished")
}

/// Keeps what it's shown of messages it cares about, as there's a lot passing through.
struct Watcher {
    last_victim: AtomicU32,
    victims: AtomicU32,
    out_of_order: AtomicBool,
    awkward_ok: AtomicU32,
    module_messages: AtomicU32,
    driver_messages: AtomicU32,
}

impl Backend for Watcher {
    fn write(&self, record: &[u8]) {
        let Ok(record) = log::decode(record) else {
            panic!("a record that can't be read: {:?}", record);
        };
        let Body::Text { level, module, message } = record.body else {
            return;
        };
        match module {
            "user_test" => {
                if let Some(number) = message.strip_prefix("victim ").and_then(|n| n.parse::<u32>().ok()) {
                    if number != self.last_victim.load(SeqCst) {
                        self.out_of_order.store(true, SeqCst);
                    }
                    self.last_victim.store(number + 1, SeqCst);
                    self.victims.fetch_add(1, SeqCst);
                }
            }
            "awkward" | "bad?name" => {
                let ok = level == Level::Warn
                    && match self.awkward_ok.load(SeqCst) {
                        0 => message == "new?line ?[2J and ? done",
                        1 => module == "bad?name" && message == "named",
                        2 => message.is_empty(),
                        3 => record.truncated || message.len() == hermes_config::LOG_MAX_MESSAGE as usize,
                        4 => message == "static",
                        _ => false,
                    };
                if ok {
                    self.awkward_ok.fetch_add(1, SeqCst);
                }
            }
            "user_logger" => {
                if message == "from a module: 42" {
                    self.module_messages.fetch_add(1, SeqCst);
                }
            }
            "driver_logger" => {
                if message == "from a driver?" {
                    self.driver_messages.fetch_add(1, SeqCst);
                }
            }
            _ => {}
        }
    }
}

static WATCHER: Watcher = Watcher {
    last_victim: AtomicU32::new(0),
    victims: AtomicU32::new(0),
    out_of_order: AtomicBool::new(false),
    awkward_ok: AtomicU32::new(0),
    module_messages: AtomicU32::new(0),
    driver_messages: AtomicU32::new(0),
};

fn watch() {
    static STARTED: AtomicBool = AtomicBool::new(false);
    if !STARTED.swap(true, SeqCst) {
        assert!(log::add_backend(&WATCHER));
    }
}

const BURST: u64 = hermes_config::LOG_USER_BURST as u64;
const RATE: u64 = hermes_config::LOG_USER_RATE as u64;

hermes::ktest! {
    fn hostile_arguments_are_refused_and_nothing_else_happens() {
        watch();
        let before = log::stats();
        assert_eq!(run(&HOSTILE), ThreadEnd::Exited(0));
        // Not a message, and not a charge against the rate limit either.
        let after = log::stats();
        assert_eq!(after.accepted, before.accepted);
        assert_eq!(after.user_limited, before.user_limited);
        // The kernel's data is what it was.
        assert!(KERNEL_DATA.iter().all(|b| *b == b'k'));
        assert_eq!(KERNEL_RAM.load(SeqCst), 0);
    }

    fn text_is_made_harmless_on_the_way_in() {
        watch();
        assert_eq!(run(&AWKWARD), ThreadEnd::Exited(0));
        log::flush();
        assert_eq!(WATCHER.awkward_ok.load(SeqCst), 5);
    }

    fn the_user_module_can_be_filtered() {
        assert_eq!(log::set_level("user", Threshold::Warn), Some(Threshold::Warn));
        assert_eq!(run(&FILTERED), ThreadEnd::Exited(0));
        assert_eq!(log::set_level("user", Threshold::Debug), Some(Threshold::Debug));
    }

    fn a_flood_gets_its_allowance_and_hurts_nobody() {
        watch();
        log::flush();
        // A clean start, with this domain's allowance full again.
        sleep(1 + 1000 * BURST / RATE.max(1));
        let before = log::stats();
        let _ = A.add_data(&A_TAKEN);
        let _ = A.add_data(&A_TICKS);
        // Lower priority than this thread, higher than the log thread.
        FLOODER.start();
        let mut sent = WATCHER.victims.load(SeqCst);
        while !FLOODER.is_finished() {
            // Someone else trying to be heard throughout the flood.
            log_info!("victim {}", sent);
            sent += 1;
            log::flush();
            sleep(1);
        }
        log::flush();
        let taken = A_TAKEN.load(SeqCst) as u64;
        let ticks = A_TICKS.load(SeqCst) as u64;
        let after = log::stats();
        let hz = hermes_config::SYS_CLOCK_TICKS_PER_SEC as u64;
        assert!(taken >= BURST, "{taken} taken");
        assert!(taken <= BURST + (ticks + 2) * RATE / hz + 1, "{taken} taken in {ticks} ticks");
        assert_eq!(after.user_limited - before.user_limited, FLOOD as u64 - taken);
        // Nobody lost a message: not this thread, not the flooder's allowance.
        assert_eq!(after.dropped, before.dropped);
        assert_eq!(WATCHER.victims.load(SeqCst), sent);
        assert!(!WATCHER.out_of_order.load(SeqCst));
    }

    fn the_limit_is_per_domain() {
        // Domain A has only just stopped flooding, and has nothing left.
        assert_eq!(run(&NEIGHBOUR), ThreadEnd::Exited(0));
        assert_eq!(B_RESULT.load(SeqCst) as u64, BURST);
    }

    fn a_loaded_module_can_log() {
        watch();
        let module = loader::load(loader::embedded("user_logger").unwrap()).unwrap();
        assert_eq!(loader::wait(module), Some(ThreadEnd::Exited(0)));
        loader::unload(module).unwrap();
        log::flush();
        assert_eq!(WATCHER.module_messages.load(SeqCst), 1);
    }

    fn a_new_domain_does_not_inherit_a_flood() {
        // The same module again gets a domain that's probably in the same slot.
        for _ in 0..3 {
            let module = loader::load(loader::embedded("user_flooder").unwrap()).unwrap();
            assert_eq!(loader::wait(module), Some(ThreadEnd::Exited(0)));
            loader::unload(module).unwrap();
        }
    }

    fn a_loaded_driver_can_log() {
        watch();
        let before = WATCHER.driver_messages.load(SeqCst);
        let module = loader::load(loader::embedded("driver_logger").unwrap()).unwrap();
        loader::unload(module).unwrap();
        log::flush();
        assert_eq!(WATCHER.driver_messages.load(SeqCst), before + 1);
    }

    fn timekeeping_for_the_flood_test_is_sane() {
        let before = time::now();
        sleep(2);
        assert!(time::now() > before);
    }
}

hermes::ktest_main!("user");
