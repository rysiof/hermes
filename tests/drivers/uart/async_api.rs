//! The asynchronous API on each board's real console UART, with what it receives fed by the runner
//! down the serial line, as `async_api.session` says, and what it sends checked by the runner too.
//!
//! The cases follow the session step by step, so they run in order, by hand.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicUsize, Ordering::SeqCst};
use hermes::sync::{Semaphore, SpinLock};
use hermes::time::Timeout;
use hermes::uart::{CONSOLE as PORT, IdleTimeout, UartError, UartEvent};
use hermes::{Arch, Cpu, ExitCode, println, test};
#[cfg(not(target_has_atomic = "ptr"))]
use hermes_arch_api::atomic::*;

const CASES: usize = 8;
const BUFFERS: usize = 4;
const BUFFER: usize = 16;
const FLOOD: usize = 1000;

static ASSEMBLED: [AtomicU8; 2048] = [const { AtomicU8::new(0) }; 2048];
static LEN: AtomicUsize = AtomicUsize::new(0);
static READY: AtomicU32 = AtomicU32::new(0);
static REQUESTS: AtomicU32 = AtomicU32::new(0);
static RELEASED: AtomicU32 = AtomicU32::new(0);
static DISABLED: AtomicU32 = AtomicU32::new(0);
static STOPPED: AtomicU32 = AtomicU32::new(0);
static TX_DONE: AtomicU32 = AtomicU32::new(0);
/// Whether a request for the next buffer gets one.
static ANSWER: AtomicBool = AtomicBool::new(true);
static SIGNAL: Semaphore = Semaphore::new(0, u32::MAX);
static FREE: SpinLock<[Option<&'static mut [u8]>; BUFFERS]> = SpinLock::new([const { None }; BUFFERS]);
/// Counted by a thread below the test's, which can only run while the test waits.
static BACKGROUND: AtomicU32 = AtomicU32::new(0);

fn take_free() -> Option<&'static mut [u8]> {
    FREE.lock().iter_mut().find_map(Option::take)
}

fn give_free(buf: &'static mut [u8]) {
    let mut free = FREE.lock();
    let slot = free.iter_mut().find(|s| s.is_none()).expect("only ours come back");
    *slot = Some(buf);
}

fn free_count() -> usize {
    FREE.lock().iter().filter(|s| s.is_some()).count()
}

fn on_event(event: UartEvent) {
    match event {
        UartEvent::TxDone(_) => {
            TX_DONE.fetch_add(1, SeqCst);
        }
        UartEvent::TxAborted { .. } => {}
        UartEvent::RxReady(bytes) => {
            let start = LEN.load(SeqCst);
            for (at, &byte) in bytes.iter().enumerate() {
                ASSEMBLED[start + at].store(byte, SeqCst);
            }
            LEN.store(start + bytes.len(), SeqCst);
            READY.fetch_add(1, SeqCst);
        }
        UartEvent::RxBufRequest => {
            REQUESTS.fetch_add(1, SeqCst);
            if ANSWER.load(SeqCst)
                && let Some(buf) = take_free()
            {
                PORT.rx_buf_rsp(buf).map_err(|(error, _)| error).expect("it asked");
            }
        }
        UartEvent::RxBufReleased(buf) => {
            RELEASED.fetch_add(1, SeqCst);
            give_free(buf);
        }
        UartEvent::RxDisabled => {
            DISABLED.fetch_add(1, SeqCst);
        }
        UartEvent::RxStopped(_) => {
            STOPPED.fetch_add(1, SeqCst);
        }
    }
    SIGNAL.give();
}

/// Waits for `done`, which events make true, for up to five seconds.
fn wait_for(what: &str, done: impl Fn() -> bool) {
    let deadline = hermes::time::uptime_millis() + 5000;
    while !done() {
        let left = deadline.saturating_sub(hermes::time::uptime_millis());
        assert!(left > 0, "{} never happened", what);
        let _ = SIGNAL.take(Timeout::from_millis(left));
    }
}

fn assembled(from: usize, to: usize) -> impl Iterator<Item = u8> {
    (from..to).map(|at| ASSEMBLED[at].load(SeqCst))
}

/// Waits for a carriage return, from `from`, and says where the line ends.
fn wait_for_line(from: usize) -> usize {
    wait_for("a line", || assembled(from, LEN.load(SeqCst)).any(|b| b == b'\r'));
    from + assembled(from, LEN.load(SeqCst)).position(|b| b == b'\r').unwrap()
}

fn checksum(bytes: impl Iterator<Item = u8>) -> u32 {
    bytes.fold(0, |sum, byte| sum.wrapping_mul(31).wrapping_add(byte.into()))
}

fn background() {
    loop {
        BACKGROUND.fetch_add(1, SeqCst);
    }
}

hermes::thread!(LOW, stack = 1024, priority = 25, background);

static TX_LINE: [u8; 200] = {
    let mut line = [b'x'; 200];
    let mut at = 0;
    while at < 199 {
        line[at] = b'a' + (at % 26) as u8;
        at += 1;
    }
    line[199] = b'\n';
    line
};

fn entry() {
    static mut STORAGE: [[u8; BUFFER]; BUFFERS] = [[0; BUFFER]; BUFFERS];
    // SAFETY: only this takes them, once.
    let storage = unsafe { &mut *core::ptr::addr_of_mut!(STORAGE) };
    for buf in storage.iter_mut() {
        give_free(buf);
    }
    test::begin("uart_async", CASES);
    PORT.set_callback(on_event).unwrap();
    LOW.start();
    test::case("sending_goes_by_interrupt_and_says_when_it_is_done", || {
        // It's 200 bytes, and no more than a FIFO's worth goes in at a time, so most of it goes from
        // the handler.
        PORT.tx(&TX_LINE).unwrap();
        wait_for("the end of sending", || TX_DONE.load(SeqCst) == 1);
        println!("sent");
    });
    test::case("a_short_line_is_said_by_the_idle_timeout", || {
        let first = take_free().unwrap();
        PORT.rx_enable(first, IdleTimeout::Micros(2000))
            .map_err(|(e, _)| e)
            .unwrap();
        assert_eq!(REQUESTS.load(SeqCst), 1, "it asks for the next at once");
        println!("ready");
        let end = wait_for_line(0);
        // It never filled a buffer, so it's only the timeout that said it.
        assert_eq!(RELEASED.load(SeqCst), 0);
        let mut line = [0; 16];
        assembled(0, end).zip(line.iter_mut()).for_each(|(b, slot)| *slot = b);
        println!("short: {}", core::str::from_utf8(&line[..end]).unwrap());
    });
    test::case("a_long_line_goes_through_many_buffers_with_nothing_lost", || {
        let from = LEN.load(SeqCst);
        let background_before = BACKGROUND.load(SeqCst);
        println!("long?");
        let end = wait_for_line(from);
        let length = end - from;
        // The thread below this one ran, which it can only do while this was waiting.
        assert!(
            BACKGROUND.load(SeqCst) > background_before,
            "nothing else ran meanwhile"
        );
        assert!(
            RELEASED.load(SeqCst) as usize >= length / BUFFER,
            "{} released",
            RELEASED.load(SeqCst)
        );
        assert_eq!(DISABLED.load(SeqCst), 0, "it never ran out of buffers");
        println!("long: {} {:#x}", length, checksum(assembled(from, end)));
    });
    test::case("a_flood_at_full_rate_is_all_kept", || {
        let from = LEN.load(SeqCst);
        println!("flood");
        wait_for("the flood", || LEN.load(SeqCst) >= from + FLOOD);
        for (index, byte) in assembled(from, from + FLOOD).enumerate() {
            assert_eq!(byte, b'a' + (index % 26) as u8, "byte {}", index);
        }
        assert_eq!(STOPPED.load(SeqCst), 0);
        println!("kept {} of {}", FLOOD, FLOOD);
    });
    test::case("stopping_says_what_came_and_hands_every_buffer_back", || {
        PORT.rx_disable().unwrap();
        assert_eq!(DISABLED.load(SeqCst), 1);
        assert_eq!(free_count(), BUFFERS);
        assert_eq!(PORT.rx_disable(), Err(UartError::NotEnabled));
        let buf = take_free().unwrap();
        let (error, buf) = PORT.rx_buf_rsp(buf).unwrap_err();
        assert_eq!(error, UartError::NotEnabled);
        give_free(buf);
    });
    // Smaller than what one interrupt brings on a UART with a FIFO, so that several fill in one go,
    // and each next one has to be asked for and given before the bytes after it are taken.
    test::case("buffers_smaller_than_a_burst_are_each_swapped_in_time", || {
        static mut SMALL: [[u8; 4]; BUFFERS] = [[0; 4]; BUFFERS];
        let mut big: [Option<&'static mut [u8]>; BUFFERS] = [const { None }; BUFFERS];
        for slot in big.iter_mut() {
            *slot = take_free();
        }
        // SAFETY: only this takes them, once.
        for buf in unsafe { &mut *core::ptr::addr_of_mut!(SMALL) }.iter_mut() {
            give_free(buf);
        }
        let (from, disabled) = (LEN.load(SeqCst), DISABLED.load(SeqCst));
        let first = take_free().unwrap();
        PORT.rx_enable(first, IdleTimeout::AtOnce).map_err(|(e, _)| e).unwrap();
        println!("small");
        wait_for("64 bytes", || LEN.load(SeqCst) >= from + 64);
        for (index, byte) in assembled(from, from + 64).enumerate() {
            assert_eq!(byte, b'A' + (index % 26) as u8, "byte {}", index);
        }
        assert_eq!(DISABLED.load(SeqCst), disabled, "it never ran out of buffers");
        PORT.rx_disable().unwrap();
        while take_free().is_some() {}
        for buf in big.into_iter().flatten() {
            give_free(buf);
        }
        println!("small: 64");
    });
    test::case("with_nowhere_to_go_it_stops_and_the_rest_wait", || {
        ANSWER.store(false, SeqCst);
        let from = LEN.load(SeqCst);
        let disabled = DISABLED.load(SeqCst);
        let first = take_free().unwrap();
        PORT.rx_enable(first, IdleTimeout::Never).map_err(|(e, _)| e).unwrap();
        println!("hold");
        wait_for("running out", || DISABLED.load(SeqCst) == disabled + 1);
        assert_eq!(LEN.load(SeqCst) - from, BUFFER);
        // Nothing's read while it's stopped.
        hermes::time::sleep(50);
        assert_eq!(LEN.load(SeqCst) - from, BUFFER);
        ANSWER.store(true, SeqCst);
        let again = take_free().unwrap();
        PORT.rx_enable(again, IdleTimeout::AtOnce).map_err(|(e, _)| e).unwrap();
        wait_for("the rest", || LEN.load(SeqCst) >= from + 40);
        let mut got = [0; 40];
        assembled(from, from + 40)
            .zip(got.iter_mut())
            .for_each(|(b, slot)| *slot = b);
        if got.iter().enumerate().any(|(i, &b)| b != b'0' + (i % 10) as u8) {
            println!("got {:?}", core::str::from_utf8(&got));
        }
        for (index, &byte) in got.iter().enumerate() {
            assert_eq!(
                byte,
                b'0' + (index % 10) as u8,
                "byte {} of {:?}",
                index,
                core::str::from_utf8(&got)
            );
        }
        println!("held {} then {}", BUFFER, 40 - BUFFER);
    });
    test::case("what_is_already_happening_is_refused", || {
        let buf = take_free().unwrap();
        let (error, buf) = PORT.rx_enable(buf, IdleTimeout::Never).unwrap_err();
        assert_eq!(error, UartError::Busy);
        give_free(buf);
        PORT.rx_disable().unwrap();
        assert_eq!(PORT.tx_abort(), Err(UartError::NotEnabled));
        assert_eq!(free_count(), BUFFERS);
    });
    test::finish(CASES);
    Cpu::exit(ExitCode::Success)
}

hermes::main!(entry);
