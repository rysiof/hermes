//! SMP on the console, as Zephyr's MCUmgr UART transport frames it (see `hermes_dfu::smp::serial`). Lines that
//! don't start with SMP's markers are dropped, so the console can still be used for text, both ways.

use super::{BUFFER, after, handle};
use crate::console::input;
use crate::time::Timeout;
use hermes_dfu::smp::serial::{self, Reassembler};

/// The longest line kept: a frame and its newline, with room for a stray carriage return.
const LINE: usize = serial::MAX_FRAME + 2;

/// Answers SMP on the console, for ever. Needs `CONFIG_CONSOLE_INPUT`'s buffer to hold a line at least.
pub fn serve() -> ! {
    serve_with(|_| {})
}

/// As `serve`, handing each line of text that isn't SMP's to `text`, without its newline.
pub fn serve_with(mut text: impl FnMut(&[u8])) -> ! {
    let mut reassembler = Reassembler::<BUFFER>::new();
    let mut response = [0u8; BUFFER];
    let mut line = [0u8; LINE];
    let mut length = 0;
    let mut overlong = false;
    loop {
        let Ok(byte) = input::read(Timeout::Forever) else {
            continue;
        };
        if byte != b'\n' {
            if length < LINE {
                line[length] = byte;
                length += 1;
            } else {
                overlong = true;
            }
            continue;
        }
        let taken = &line[..length];
        let whole = !overlong;
        length = 0;
        overlong = false;
        if !whole {
            continue;
        }
        if !Reassembler::<BUFFER>::is_frame(taken) {
            text(taken.strip_suffix(b"\r").unwrap_or(taken));
            continue;
        }
        let Some(Ok(packet)) = reassembler.feed(taken) else {
            continue;
        };
        let (size, action) = handle(packet, &mut response);
        if size == 0 {
            continue;
        }
        serial::encode(&response[..size], |frame| {
            // Markers and base64 are ASCII.
            if let Ok(text) = core::str::from_utf8(frame) {
                crate::print!("{}", text);
            }
        });
        after(action);
    }
}
