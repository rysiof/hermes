//! Power domains: devices whose whole job is to supply other devices with power. The kernel's
//! `pm::domain` does the work of keeping what's below them in step.

#[cfg(CONFIG_POWER_DOMAIN_SIM)]
pub mod sim;
