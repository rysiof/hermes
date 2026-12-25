//! `usbd status`, `USBD_SHELL`: the device's state, address and configuration. Only on the virtual bus: usbredir's
//! controller has a UART driven by interrupts, which can't be had with the shell's console input.

use crate::shell::Shell;
use core::fmt::Write;

fn status(shell: &mut Shell, _args: &[&str]) -> Result<(), i32> {
    let Some(state) = super::state() else {
        let _ = writeln!(shell, "usbd: not enabled");
        return Err(-19);
    };
    let (address, configuration) = super::address().unwrap_or((0, 0));
    let _ = writeln!(shell, "{state:?}, address {address}, configuration {configuration}");
    Ok(())
}

crate::shell_group!("usbd", help = "The USB device");
crate::shell_cmd!(
    "usbd status",
    help = "The device's state, address and configuration",
    handler = status
);
