//! A record as a line of text. `tools/log_decode` produces the same lines from a binary stream.

use super::Level;
use super::record::{Arg, Body, Record};
use core::fmt::{self, Write};

fn level_name(level: Level) -> &'static str {
    match level {
        Level::Error => "err",
        Level::Warn => "wrn",
        Level::Info => "inf",
        Level::Debug => "dbg",
    }
}

fn write_prefix<W: Write + ?Sized>(record: &Record<'_>, tick_hz: u64, out: &mut W) -> fmt::Result {
    let hz = tick_hz.max(1);
    let (seconds, part) = (record.header.ticks / hz, record.header.ticks % hz);
    write!(out, "[{:05}.{:03}] ", seconds, part.saturating_mul(1000) / hz)
}

fn write_source<W: Write + ?Sized>(record: &Record<'_>, level: Level, out: &mut W) -> fmt::Result {
    write!(out, "<{}> ", level_name(level))?;
    if record.header.from_isr {
        write!(out, "isr ")
    } else {
        write!(out, "t{} ", record.header.thread)
    }
}

/// A dictionary record's argument, as the line has it.
pub(super) fn write_arg<W: Write + ?Sized, E>(arg: Result<Arg<'_>, E>, out: &mut W) -> fmt::Result {
    match arg {
        Ok(Arg::Uint(value)) => write!(out, "{}", value),
        Ok(Arg::I8(value)) => write!(out, "{}", value),
        Ok(Arg::I16(value)) => write!(out, "{}", value),
        Ok(Arg::I32(value)) => write!(out, "{}", value),
        Ok(Arg::I64(value)) => write!(out, "{}", value),
        Ok(Arg::Bool(value)) => write!(out, "{}", value),
        Ok(Arg::Char(value)) => write!(out, "{}", value),
        Ok(Arg::Str(value)) => write!(out, "{}", value),
        Err(_) => write!(out, "<damaged>"),
    }
}

/// Writes a record on one line, without its line ending. A dictionary record has no format string
/// to hand, so its numbers and arguments stand in, and the host tool can do better.
pub fn write_line<W: Write + ?Sized>(record: &Record<'_>, tick_hz: u64, out: &mut W) -> fmt::Result {
    write_prefix(record, tick_hz, out)?;
    match record.body {
        Body::Text { level, module, message } => {
            write_source(record, level, out)?;
            write!(out, "{}: {}", module, message)?;
        }
        Body::Dictionary {
            level,
            module,
            site,
            args,
        } => {
            write_source(record, level, out)?;
            write!(out, "#{:04x}: #{:08x}", module, site)?;
            for arg in args {
                out.write_char(' ')?;
                write_arg(arg, out)?;
            }
        }
        Body::Dropped { count } => write!(out, "--- {} messages dropped ---", count)?,
    }
    if record.truncated {
        out.write_str(" <truncated>")?;
    }
    Ok(())
}

/// A fixed buffer to format into, where text past its end is dropped.
pub struct FixedText<const N: usize> {
    bytes: [u8; N],
    len: usize,
}

impl<const N: usize> FixedText<N> {
    pub const fn new() -> Self {
        Self { bytes: [0; N], len: 0 }
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes[..self.len]
    }
}

impl<const N: usize> Default for FixedText<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> Write for FixedText<N> {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        let kept = super::record::cut(text, N - self.len);
        self.bytes[self.len..self.len + kept.len()].copy_from_slice(kept.as_bytes());
        self.len += kept.len();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::record::{Header, Writer, decode};
    use super::*;
    use std::string::String;

    fn line_of(bytes: &[u8]) -> String {
        let mut line = String::new();
        write_line(&decode(bytes).unwrap(), 1000, &mut line).unwrap();
        line
    }

    const HEADER: Header = Header {
        thread: 3,
        ticks: 61_234,
        from_isr: false,
    };

    #[test]
    fn text_lines_look_as_documented() {
        let mut buffer = [0; 64];
        let mut writer = Writer::text(&mut buffer, Level::Warn, HEADER, "sensor");
        write!(writer, "reading {}", 7).unwrap();
        let len = writer.finish();
        assert_eq!(line_of(&buffer[..len]), "[00061.234] <wrn> t3 sensor: reading 7");
    }

    #[test]
    fn each_level_has_its_name() {
        for (level, name) in [
            (Level::Error, "err"),
            (Level::Warn, "wrn"),
            (Level::Info, "inf"),
            (Level::Debug, "dbg"),
        ] {
            let mut buffer = [0; 64];
            let len = Writer::text(&mut buffer, level, HEADER, "m").finish();
            assert!(line_of(&buffer[..len]).contains(name));
        }
    }

    #[test]
    fn interrupts_say_so_instead_of_a_thread() {
        let mut buffer = [0; 64];
        let header = Header {
            from_isr: true,
            ..HEADER
        };
        let mut writer = Writer::text(&mut buffer, Level::Error, header, "m");
        write!(writer, "x").unwrap();
        let len = writer.finish();
        assert_eq!(line_of(&buffer[..len]), "[00061.234] <err> isr m: x");
    }

    #[test]
    fn a_dictionary_record_without_its_dictionary_shows_numbers() {
        let mut buffer = [0; 64];
        let mut writer = Writer::dictionary(&mut buffer, Level::Info, HEADER, 0xbeef, 0x1234);
        writer.arg(Arg::Uint(9));
        writer.arg(Arg::I8(-1));
        writer.arg(Arg::Str("s"));
        writer.arg(Arg::Bool(true));
        writer.arg(Arg::Char('c'));
        let len = writer.finish();
        assert_eq!(
            line_of(&buffer[..len]),
            "[00061.234] <inf> t3 #beef: #00001234 9 -1 s true c"
        );
    }

    #[test]
    fn drops_are_reported() {
        let mut buffer = [0; 32];
        let len = Writer::dropped(&mut buffer, HEADER, 42);
        assert_eq!(line_of(&buffer[..len]), "[00061.234] --- 42 messages dropped ---");
    }

    #[test]
    fn truncation_shows() {
        let mut buffer = [0; 8];
        let mut writer = Writer::text(&mut buffer, Level::Info, HEADER, "");
        write!(writer, "a long message").unwrap();
        let len = writer.finish();
        assert!(line_of(&buffer[..len]).ends_with(" <truncated>"));
    }

    #[test]
    fn timestamps_cope_with_odd_tick_rates() {
        let header = Header {
            thread: 0,
            ticks: 15,
            from_isr: false,
        };
        let mut buffer = [0; 16];
        let len = Writer::dropped(&mut buffer, header, 1);
        let mut line = String::new();
        write_line(&decode(&buffer[..len]).unwrap(), 10, &mut line).unwrap();
        assert!(line.starts_with("[00001.500]"), "{line}");
        let mut line = String::new();
        write_line(&decode(&buffer[..len]).unwrap(), 0, &mut line).unwrap();
        assert!(line.starts_with("[00015.000]"), "{line}");
    }

    #[test]
    fn fixed_text_keeps_what_fits() {
        let mut text = FixedText::<4>::new();
        write!(text, "ab").unwrap();
        write!(text, "cde").unwrap();
        assert_eq!(text.as_bytes(), b"abcd");
        let mut text = FixedText::<2>::default();
        write!(text, "aé").unwrap();
        assert_eq!(text.as_bytes(), b"a");
    }
}
