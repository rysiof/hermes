//! What comes in at the console, fed by the test runner down each board's real serial port.
//!
//! The cases follow the session in `serial.session` step by step, so they have to run in order,
//! which is why they aren't `ktest!`s. Every reply is checked by the runner, and the numbers by this.
#![no_std]
#![no_main]

use hermes::console::input;
use hermes::sync::WaitError;
use hermes::time::Timeout;
use hermes::{Arch, Cpu, ExitCode, println, test};

const CASES: usize = 5;
const BUFFER: usize = hermes_config::CONSOLE_INPUT_BUFFER_SIZE as usize;
/// The runner's flood has this many bytes, which is more than the buffer takes.
const FLOOD: usize = 1000;

/// Reads up to a carriage return, which isn't kept.
fn read_line(buffer: &mut [u8]) -> usize {
    let mut length = 0;
    loop {
        let byte = input::read(Timeout::Forever).unwrap();
        if byte == b'\r' {
            return length;
        }
        buffer[length] = byte;
        length += 1;
    }
}

fn sleep_a_moment() {
    hermes::time::sleep(1);
}

/// A running sum, enough to tell whether anything in a long line went missing or moved.
fn checksum(bytes: &[u8]) -> u32 {
    bytes
        .iter()
        .fold(0, |sum, &byte| sum.wrapping_mul(31).wrapping_add(byte.into()))
}

fn entry() {
    test::begin("serial", CASES);
    test::case("nothing_there_is_said_at_once_and_by_timeout", || {
        assert_eq!(input::try_read(), None);
        assert_eq!(input::read(Timeout::NoWait), Err(WaitError::WouldBlock));
        assert_eq!(input::read(Timeout::from_millis(5)), Err(WaitError::TimedOut));
    });
    println!("ready");
    let mut line = [0; 512];
    test::case("a_line_comes_in_by_interrupt", || {
        let length = read_line(&mut line);
        // Before replying, as what the reply sets off shows up here.
        let stats = input::stats();
        println!("short: {}", core::str::from_utf8(&line[..length]).unwrap());
        assert!(stats.interrupts > 0, "bytes came without the interrupt");
        assert_eq!(stats.received as usize, length + 1);
        assert_eq!(stats.dropped, 0);
    });
    test::case("a_line_longer_than_any_fifo_stays_whole", || {
        let length = read_line(&mut line);
        let stats = input::stats();
        println!("long: {} {:#x}", length, checksum(&line[..length]));
        // These have a FIFO that interrupts at 8 bytes, so a handler that took only one byte per
        // interrupt, or a FIFO not set up to wait for more, would take one for each. Counted since
        // the start, as some of this line may have come before the last reply was out.
        #[cfg(any(CONFIG_UART_NS16550, CONFIG_UART_NS16550_PIO))]
        assert!(stats.interrupts * 2 < stats.received, "{:?}", stats);
        let _ = stats;
    });
    test::case("any_byte_gets_through", || {
        let length = read_line(&mut line);
        println!("bytes: {:02x?}", &line[..length]);
    });
    test::case("what_finds_the_buffer_full_is_dropped_and_counted", || {
        let before = input::stats();
        println!("flood");
        while (input::stats().received - before.received) < FLOOD as u32 {
            sleep_a_moment();
        }
        let stats = input::stats();
        assert_eq!(stats.received - before.received, FLOOD as u32);
        assert_eq!((stats.dropped - before.dropped) as usize, FLOOD - BUFFER);
        // The first come are what's kept, in order.
        for index in 0..BUFFER {
            assert_eq!(input::try_read(), Some(b'a' + (index % 26) as u8), "byte {}", index);
        }
        assert_eq!(input::try_read(), None);
        println!("kept {} of {}", BUFFER, FLOOD);
    });
    test::finish(CASES);
    Cpu::exit(ExitCode::Success)
}

hermes::main!(entry);
