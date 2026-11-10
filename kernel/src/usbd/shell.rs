//! `usbd status`, `USBD_SHELL`: the device's state, address and configuration, and what its controller has
//! done, as Zephyr's `usbd_shell` shows less of.

use crate::shell::Shell;
use core::fmt::Write;

fn status(shell: &mut Shell, _args: &[&str]) -> Result<(), i32> {
    let Some(state) = super::state() else {
        let _ = writeln!(shell, "usbd: not enabled");
        return Err(-19);
    };
    let (address, configuration) = super::address().unwrap_or((0, 0));
    let _ = writeln!(shell, "{state:?}, address {address}, configuration {configuration}");
    #[cfg(CONFIG_UDC_USBREDIR)]
    {
        let counts = super::usbredir::counts();
        let _ = writeln!(
            shell,
            "usbredir: {} packets, {} resets, {} control, {} bulk in, {} bulk out, {} interrupt in",
            counts.packets, counts.resets, counts.control, counts.bulk_in, counts.bulk_out, counts.interrupt_in
        );
    }
    Ok(())
}

crate::shell_group!("usbd", help = "The USB device");
crate::shell_cmd!(
    "usbd status",
    help = "The device's state and its controller's counts",
    handler = status
);
