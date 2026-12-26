//! The modem subsystem, after Zephyr's `subsys/modem`: [`pipe`]s to a modem, the board's modem UART as one,
//! [`chat`] scripts over any pipe, [`cmux`] channels over one, and a [`cellular`] modem's driver that puts
//! them together and ends in PPP. What decides anything is `hermes_kcore::modem`, tested on the host; this
//! holds it, waits and moves bytes.
//!
//! ```ignore
//! let modem = hermes::modem::cellular::bring_up(&hermes::modem::cellular::Config::default())?;
//! println!("{} on {}", modem.info.imei(), modem.interface.ipv4().unwrap().address);
//! ```

#[cfg(CONFIG_MODEM_CELLULAR)]
pub mod cellular;
#[cfg(CONFIG_MODEM_CHAT)]
pub mod chat;
#[cfg(CONFIG_MODEM_CMUX)]
pub mod cmux;
#[cfg(CONFIG_MODEM_PIPE)]
pub mod pipe;
#[cfg(CONFIG_MODEM_BACKEND_UART)]
pub mod uart;
