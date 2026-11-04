//! The modem subsystem's decisions, after Zephyr's `subsys/modem`: [`chat`] scripts of AT commands, and
//! [`cmux`], 3GPP TS 27.010's multiplexer. Nothing here waits or touches a device: the kernel's
//! `hermes::modem` runs them over its pipes.

pub mod chat;
pub mod cmux;
