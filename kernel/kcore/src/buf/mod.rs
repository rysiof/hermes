//! Buffers: a ring of bytes, or of records, and packet buffers. Each takes `&mut self` for everything
//! and knows nothing of interrupts, so whoever shares one has to mask them around each call, which
//! `SpinLock` does, and calls are short enough for that.

pub mod pbuf;
pub mod ring_buffer;
