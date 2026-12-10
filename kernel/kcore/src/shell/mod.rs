//! A command shell over any stream of bytes, with no thread or device in sight: line editing and
//! history, splitting a line into arguments, finding commands, generating help and completing
//! words. What's stored here is lent as const generics, as there's no heap to count on.
//!
//! The kernel's `shell` module is what connects this to a serial port and a linker section.

pub mod command;
pub mod editor;
pub mod overlay;
pub mod parse;
pub mod telnet;

#[cfg(test)]
mod terminal;

/// Where a shell's output goes.
pub trait Output {
    fn put(&mut self, bytes: &[u8]);
}

/// Writes a number in decimal, for an escape sequence.
fn put_decimal(out: &mut dyn Output, mut value: usize) {
    let mut digits = [0; 20];
    let mut start = digits.len();
    loop {
        start -= 1;
        digits[start] = b'0' + (value % 10) as u8;
        value /= 10;
        if value == 0 {
            break;
        }
    }
    out.put(&digits[start..]);
}

/// Moves the cursor along the line, or nowhere for zero, which a terminal would take as one.
fn put_move(out: &mut dyn Output, count: usize, direction: u8) {
    if count > 0 {
        out.put(b"\x1b[");
        put_decimal(out, count);
        out.put(&[direction]);
    }
}

fn put_left(out: &mut dyn Output, count: usize) {
    put_move(out, count, b'D');
}

fn put_right(out: &mut dyn Output, count: usize) {
    put_move(out, count, b'C');
}
