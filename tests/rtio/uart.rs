//! RTIO's iodev over the asynchronous UART, on each board's console, with what it reads written by the
//! runner down the line as `uart.session` says. It needs no thread: the UART's handler finishes each
//! request, and starts the next.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicU32, Ordering::SeqCst};
use hermes::rtio::{CqeBuf, RtioError, Sqe};
use hermes::time::Timeout;
use hermes::{Arch, Cpu, ExitCode, println, test};
#[cfg(not(target_has_atomic = "ptr"))]
use hermes_arch_api::atomic::*;

hermes::rtio_define!(R, sqes = 4, cqes = 8, pool = 8 * 16);
// Reads end once the line has been quiet for 20 ms after a byte: at least a tick, on every board.
hermes::rtio_uart_iodev!(
    SERIAL,
    hermes::uart::ConsoleDevice,
    &hermes::uart::CONSOLE,
    Some(20_000)
);

const CASES: usize = 4;
const LONG: Timeout = Timeout::from_millis(5000);

static BACKGROUND: AtomicU32 = AtomicU32::new(0);

fn background() {
    loop {
        BACKGROUND.fetch_add(1, SeqCst);
    }
}

hermes::thread!(LOW, stack = 1024, priority = 25, background);

fn entry() {
    test::begin("rtio_uart", CASES);
    LOW.start();
    test::case("a_write_goes_out_by_the_uart_s_interrupt", || {
        static HELLO: &[u8] = b"rtio says hello\n";
        R.prepare(Sqe::write(&SERIAL, HELLO).userdata(1)).unwrap();
        R.submit(1, LONG).unwrap();
        let cqe = R.consume().unwrap();
        assert_eq!((cqe.userdata, cqe.result), (1, Ok(HELLO.len())));
    });
    test::case("a_read_ends_when_the_line_goes_quiet_and_others_run_meanwhile", || {
        static mut LINE: [u8; 64] = [0; 64];
        // SAFETY: only this takes it, once.
        let mut line: &'static mut [u8] = unsafe { &mut *core::ptr::addr_of_mut!(LINE) };
        let mut text = [0u8; 64];
        let mut length = 0;
        let mut reads = 0;
        let before = BACKGROUND.load(SeqCst);
        println!("ready");
        // The line can come in pieces, with a quiet moment between, which ends a read.
        while !text[..length].contains(&b'\r') {
            R.prepare(Sqe::read(&SERIAL, line)).unwrap();
            R.submit(0, LONG).unwrap();
            let cqe = R.consume_block(LONG).unwrap();
            let count = cqe.result.unwrap();
            let CqeBuf::Rx(buf) = cqe.buf else {
                panic!("the buffer comes back")
            };
            text[length..length + count].copy_from_slice(&buf[..count]);
            length += count;
            reads += 1;
            line = buf;
        }
        let ran = BACKGROUND.load(SeqCst) - before;
        let text = core::str::from_utf8(&text[..length]).unwrap().trim_end_matches('\r');
        if ran == 0 {
            println!("nothing else ran in {} reads of {:?}", reads, text);
        }
        println!("read: {}", text);
        assert!(ran > 0, "nothing ran while this waited");
    });
    test::case("a_multishot_read_streams_into_the_pool_with_nothing_lost", || {
        let handle = R.prepare(Sqe::read_multishot(&SERIAL, 1, 16).userdata(7)).unwrap();
        R.submit(0, LONG).unwrap();
        println!("stream");
        let mut got = [0u8; 40];
        let mut length = 0;
        let mut rounds = 0;
        while length < got.len() {
            let cqe = R.consume_block(LONG).unwrap();
            assert_eq!(cqe.userdata, 7);
            let count = cqe.result.unwrap();
            let CqeBuf::Pool(bytes) = cqe.buf else {
                panic!("each round has its buffer")
            };
            assert_eq!(bytes.len(), count);
            got[length..length + count].copy_from_slice(&bytes);
            length += count;
            rounds += 1;
        }
        for (index, &byte) in got.iter().enumerate() {
            assert_eq!(byte, b'0' + (index % 10) as u8, "byte {}", index);
        }
        assert!(rounds >= 3, "16 bytes a round at most");
        println!("streamed {}", length);
        // It's waiting for more, and stops now, as cancelling tells the iodev.
        R.cancel(handle).unwrap();
        let last = R.consume_block(LONG).unwrap();
        assert_eq!(last.result, Err(RtioError::Canceled));
        assert_eq!(R.in_use(), 0);
        assert_eq!(R.pool_stats().unwrap().allocated, 0);
    });
    test::case("a_write_chained_after_a_read_waits_for_it", || {
        static mut WORD: [u8; 4] = [0; 4];
        // SAFETY: only this takes it, once.
        let word = unsafe { &mut *core::ptr::addr_of_mut!(WORD) };
        static REPLY: &[u8] = b"then the reply\n";
        R.prepare(Sqe::read(&SERIAL, word).chained().userdata(1)).unwrap();
        R.prepare(Sqe::write(&SERIAL, REPLY).userdata(2)).unwrap();
        R.submit(0, LONG).unwrap();
        println!("word?");
        R.wait_for(2, LONG).unwrap();
        let read = R.consume().unwrap();
        assert_eq!((read.userdata, read.result), (1, Ok(4)));
        assert!(matches!(read.buf, CqeBuf::Rx(w) if w == b"ping"));
        assert_eq!(R.consume().unwrap().result, Ok(REPLY.len()));
    });
    test::finish(CASES);
    Cpu::exit(ExitCode::Success)
}

hermes::main!(entry);
