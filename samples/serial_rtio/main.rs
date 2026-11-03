//! A line service on the serial port, through RTIO: what's typed streams in by a multishot read into
//! the context's pool, which the UART's interrupt keeps going with no thread of its own, and each line
//! goes back in capitals by a write to the same iodev. `quit` cancels the stream and ends it.
#![no_std]
#![no_main]

use hermes::rtio::{CqeBuf, RtioError, Sqe};
use hermes::time::Timeout;
use hermes::{ExitCode, println};

// Eight blocks of 16 bytes for what comes in, and room for every completion that can be waiting.
hermes::rtio_define!(R, sqes = 8, cqes = 16, pool = 8 * 16);
// A read ends when its block's full, or the line's been quiet for 20 ms. Reading and writing are
// separate iodevs of it, so that the stream doesn't hold back the replies.
hermes::rtio_uart_iodev!(
    SERIAL,
    hermes::uart::ConsoleDevice,
    &hermes::uart::CONSOLE,
    Some(20_000)
);

const STREAM: usize = 1;
const REPLY: usize = 2;
const LINE: usize = 64;
/// Replies that can be on their way at once, each in a buffer of its own.
const SLOTS: usize = 4;

static mut REPLIES: [[u8; LINE + 3]; SLOTS] = [[0; LINE + 3]; SLOTS];

/// Lines waiting for a reply buffer to come free.
struct Pending {
    lines: [([u8; LINE], usize); 8],
    head: usize,
    len: usize,
}

impl Pending {
    fn push(&mut self, line: &[u8]) {
        assert!(self.len < self.lines.len(), "typed faster than the replies go");
        let slot = &mut self.lines[(self.head + self.len) % self.lines.len()];
        slot.0[..line.len()].copy_from_slice(line);
        slot.1 = line.len();
        self.len += 1;
    }

    fn pop(&mut self) -> Option<([u8; LINE], usize)> {
        if self.len == 0 {
            return None;
        }
        let line = self.lines[self.head];
        self.head = (self.head + 1) % self.lines.len();
        self.len -= 1;
        Some(line)
    }
}

fn entry() {
    // Reading starts before anything's said, as a UART's FIFO is cleared when the port is first taken.
    let stream = R
        .prepare(Sqe::read_multishot(SERIAL.rx(), 1, 16).userdata(STREAM))
        .unwrap();
    R.submit(0, Timeout::NoWait).unwrap();
    println!("Serial RTIO sample: type a line, and `quit` to end it");

    let mut pending = Pending {
        lines: [([0; LINE], 0); 8],
        head: 0,
        len: 0,
    };
    let (mut line, mut length) = ([0u8; LINE], 0);
    let (mut sent, mut in_flight, mut bytes) = (0, 0, 0);
    let mut quitting = false;
    loop {
        let cqe = R.consume_block(Timeout::Forever).unwrap();
        match (cqe.userdata, cqe.buf) {
            (STREAM, CqeBuf::Pool(data)) => {
                bytes += data.len();
                for &byte in data.iter() {
                    match byte {
                        b'\r' | b'\n' if length == 0 => {}
                        b'\r' | b'\n' if &line[..length] == b"quit" => quitting = true,
                        b'\r' | b'\n' => pending.push(&line[..length]),
                        _ if length < LINE => {
                            line[length] = byte;
                            length += 1;
                            continue;
                        }
                        _ => continue,
                    }
                    length = 0;
                }
                // The pool's memory goes back here, as `data` is dropped.
            }
            (STREAM, _) => {
                // The stream's over: cancelled, unless something went wrong.
                assert_eq!(cqe.result, Err(RtioError::Canceled));
                break;
            }
            (REPLY, _) => in_flight -= 1,
            _ => {}
        }
        while in_flight < SLOTS
            && let Some((text, length)) = pending.pop()
        {
            // Replies finish in the order they're sent, so the slot sent `SLOTS` ago is back.
            // SAFETY: that's the only write that had this slot, and its completion's been seen.
            let out = unsafe { &mut *core::ptr::addr_of_mut!(REPLIES[sent % SLOTS]) };
            out[..2].copy_from_slice(b"> ");
            for (to, from) in out[2..].iter_mut().zip(&text[..length]) {
                *to = from.to_ascii_uppercase();
            }
            out[2 + length] = b'\n';
            let reply: &'static [u8] = &out[..3 + length];
            R.prepare(Sqe::write(SERIAL.tx(), reply).userdata(REPLY)).unwrap();
            R.submit(0, Timeout::NoWait).unwrap();
            sent += 1;
            in_flight += 1;
        }
        if quitting && pending.len == 0 && in_flight == 0 {
            R.cancel(stream).unwrap();
            quitting = false;
        }
    }
    println!(
        "{} lines and {} bytes, by {} RTIO requests",
        sent,
        bytes,
        R.stats().submitted
    );
    println!("bye");
    hermes::exit(ExitCode::Success);
}

hermes::main!(entry);
