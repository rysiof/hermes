//! A record as an RFC 5424 syslog message, as Zephyr's `LOG_OUTPUT_FLAG_FORMAT_SYSLOG` writes it for
//! `LOG_BACKEND_NET`:
//!
//! ```text
//! <134>1 1970-01-01T00:00:01.234000Z hermes t3 - - - sensor: reading 7
//! ```
//!
//! The priority is facility 16, `local0`, as Zephyr's, times 8, plus the severity: 3 for an error, 4 a
//! warning, 6 information and 7 debugging. Version 1. The timestamp is the record's, since boot, as
//! Zephyr's is without SNTP, so it's in 1970. HOSTNAME, then APP-NAME, which is the thread, `t3` or `isr`,
//! as Zephyr puts the thread's name there. No PROCID, MSGID or structured data, as Zephyr without
//! `LOG_BACKEND_NET_RFC5424_STRUCTURED_DATA`. Then the message, as the text line has it, with no time,
//! level or thread, and no line ending. Header fields are printable US-ASCII without spaces, as RFC 5424
//! says: anything else in a host name becomes `_`, and an empty one `-`.

use super::Level;
use super::record::{Body, Record};
use crate::calendar::DateTime;
use core::fmt::{self, Write};

/// `local0`.
pub const FACILITY: u8 = 16;

/// RFC 5424's severity for a level.
pub const fn severity(level: Level) -> u8 {
    match level {
        Level::Error => 3,
        Level::Warn => 4,
        Level::Info => 6,
        Level::Debug => 7,
    }
}

/// Writes `text` as a header field: `-` if it's empty, and `_` for what may not be in one.
fn write_field<W: Write + ?Sized>(text: &str, max: usize, out: &mut W) -> fmt::Result {
    if text.is_empty() {
        return out.write_char('-');
    }
    for c in text.chars().take(max) {
        out.write_char(if ('!'..='~').contains(&c) { c } else { '_' })?;
    }
    Ok(())
}

/// Writes one message, without a line ending. `tick_hz` is what the record's time counts in.
pub fn write_message<W: Write + ?Sized>(record: &Record<'_>, tick_hz: u64, hostname: &str, out: &mut W) -> fmt::Result {
    let level = match record.body {
        Body::Text { level, .. } | Body::Dictionary { level, .. } => level,
        // What's missing could have been anything; a warning that it is.
        Body::Dropped { .. } => Level::Warn,
    };
    write!(out, "<{}>1 ", FACILITY * 8 + severity(level))?;
    let hz = tick_hz.max(1);
    let seconds = record.header.ticks / hz;
    let micros = (record.header.ticks % hz).saturating_mul(1_000_000) / hz;
    match DateTime::from_unix(seconds) {
        Some(t) => write!(
            out,
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:06}Z ",
            t.year, t.month, t.day, t.hour, t.minute, t.second, micros
        )?,
        // RFC 5424's NILVALUE, for a time beyond the calendar.
        None => out.write_str("- ")?,
    }
    // RFC 5424's limits: 255 for HOSTNAME, 48 for APP-NAME.
    write_field(hostname, 255, out)?;
    if record.header.from_isr {
        out.write_str(" isr")?;
    } else {
        write!(out, " t{}", record.header.thread)?;
    }
    out.write_str(" - - - ")?;
    match record.body {
        Body::Text { module, message, .. } => write!(out, "{}: {}", module, message)?,
        Body::Dictionary { module, site, args, .. } => {
            write!(out, "#{:04x}: #{:08x}", module, site)?;
            for arg in args {
                out.write_char(' ')?;
                super::text::write_arg(arg, out)?;
            }
        }
        Body::Dropped { count } => write!(out, "--- {} messages dropped ---", count)?,
    }
    if record.truncated {
        out.write_str(" <truncated>")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::log::record::Header;
    use std::string::String;

    fn text(level: Level, ticks: u64, from_isr: bool, message: &'static str) -> Record<'static> {
        Record {
            header: Header {
                thread: 3,
                ticks,
                from_isr,
            },
            truncated: false,
            body: Body::Text {
                level,
                module: "sensor",
                message,
            },
        }
    }

    fn message(record: &Record, hostname: &str) -> String {
        let mut out = String::new();
        write_message(record, 1000, hostname, &mut out).unwrap();
        out
    }

    #[test]
    fn as_zephyr_writes_it() {
        assert_eq!(
            message(&text(Level::Info, 1234, false, "reading 7"), "hermes"),
            "<134>1 1970-01-01T00:00:01.234000Z hermes t3 - - - sensor: reading 7"
        );
    }

    #[test]
    fn each_level_has_its_severity() {
        for (level, pri) in [
            (Level::Error, 131),
            (Level::Warn, 132),
            (Level::Info, 134),
            (Level::Debug, 135),
        ] {
            assert!(message(&text(level, 0, false, "x"), "h").starts_with(&std::format!("<{pri}>1 ")));
        }
    }

    #[test]
    fn days_and_interrupts() {
        // A day, an hour, a minute and a second and a half, at 1000 ticks a second.
        let ticks = (86_400 + 3_600 + 60 + 1) * 1000 + 500;
        assert_eq!(
            message(&text(Level::Warn, ticks, true, "late"), "node-1"),
            "<132>1 1970-01-02T01:01:01.500000Z node-1 isr - - - sensor: late"
        );
    }

    #[test]
    fn a_host_name_is_one_printable_word() {
        assert_eq!(
            message(&text(Level::Info, 0, false, "m"), "a b\u{e9}"),
            "<134>1 1970-01-01T00:00:00.000000Z a_b_ t3 - - - sensor: m"
        );
        assert!(message(&text(Level::Info, 0, false, "m"), "").contains("Z - t3 "));
    }

    #[test]
    fn drops_are_warnings() {
        let record = Record {
            header: Header {
                thread: 0,
                ticks: 0,
                from_isr: false,
            },
            truncated: false,
            body: Body::Dropped { count: 4 },
        };
        assert!(message(&record, "h").starts_with("<132>1 "));
        assert!(message(&record, "h").ends_with("--- 4 messages dropped ---"));
    }
}
