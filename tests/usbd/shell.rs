//! The shell's `usbd status` (`USBD_SHELL`), typed by the runner: see `shell.session`, where a host on the virtual bus
//! configures the device in between.
#![no_std]
#![no_main]

use hermes::shell::Shell;
use hermes::sync::Semaphore;
use hermes::time::Timeout;
use hermes::usbd::{self, Identity, Speed};
use hermes::{ExitCode, test};
use hermes_kcore::usb::enumerate;

static DONE: Semaphore = Semaphore::new(0, 1);

hermes::shell_group!("test", help = "For this test");

fn enable(_shell: &mut Shell, _args: &[&str]) -> Result<(), i32> {
    usbd::enable(Identity::zephyr(0x0001, "Hermes CDC ACM"), Speed::High).map_err(|_| -5)
}

hermes::shell_cmd!("test enable", help = "Starts the USB device", handler = enable);

fn configure(_shell: &mut Shell, _args: &[&str]) -> Result<(), i32> {
    let mut host = usbd::virtual_bus::host(5_000);
    host.attach(9).map_err(|_| -5)?;
    enumerate::describe(&mut host).map_err(|_| -5)?;
    host.configure(1).map_err(|_| -5)
}

hermes::shell_cmd!(
    "test configure",
    help = "Gives the device address 9 and its configuration, as a host",
    handler = configure
);

fn done(_shell: &mut Shell, _args: &[&str]) -> Result<(), i32> {
    DONE.give();
    Ok(())
}

hermes::shell_cmd!("test done", help = "Ends the test", handler = done);

fn entry() {
    test::begin("usbd_shell", 1);
    DONE.take(Timeout::Forever).unwrap();
    test::case("the_device_was_started", || assert!(usbd::state().is_some()));
    test::finish(1);
    hermes::exit(ExitCode::Success)
}

hermes::main!(entry);
