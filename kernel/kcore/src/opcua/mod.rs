//! An OPC UA server, after Part 7's Micro Embedded Device Server profile: UA TCP and UA Binary (Part 6), a
//! secure channel with SecurityPolicy None, an anonymous session, and Part 4's discovery, session, view,
//! attribute and subscription services over a small address space.
//!
//! Nothing here has a socket or a clock: `hermes::opcua` hands each message in with the time, as OPC UA's
//! DateTime, and sends what comes back.

pub mod binary;
pub mod ids;
pub mod server;
pub mod space;
pub mod status;

#[cfg(test)]
mod asyncua_session;
#[cfg(test)]
mod tests;
