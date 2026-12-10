//! Logging's decisions and formats, with no kernel in sight: what passes a filter, how a message
//! is laid out, the queue messages wait in, and how a flood is limited.
//!
//! A message is a *record*, in the same layout whichever way the image logs: its text if the image
//! carries format strings, or a format string's number and its arguments if not. Everything that
//! reads records assumes they're damaged, as they've been over a serial line by then.

pub mod filter;
pub mod format;
pub mod frame;
pub mod id;
pub mod queue;
pub mod rate;
pub mod record;
pub mod syslog;
pub mod text;

pub use filter::Threshold;
pub use hermes_abi::LogLevel as Level;
