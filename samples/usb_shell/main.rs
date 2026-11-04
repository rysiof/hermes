//! The shell on the console, with the USB host's `usb list`, which looks at every port and lists what's
//! there, and `exit` to end the image. QEMU gives it a keyboard and a USB serial port.
//!
//!     bazel run //samples/usb_shell:usb_shell_qemu_x86_64
//!
//! Then type `usb list`, or `exit`.
#![no_std]
#![no_main]

use hermes::shell::Shell;
use hermes::sync::Semaphore;
use hermes::time::Timeout;
use hermes::{ExitCode, println};

static DONE: Semaphore = Semaphore::new(0, 1);

fn exit(_shell: &mut Shell, _args: &[&str]) -> Result<(), i32> {
    DONE.give();
    Ok(())
}

hermes::shell_cmd!("exit", help = "Ends the sample", handler = exit);

fn entry() {
    println!("Hermes USB shell sample: try `usb list`, and `exit` to end it");
    // The shell has its own thread, and the USB host is started by the first command that asks for it.
    DONE.take(Timeout::Forever).unwrap();
    println!("bye");
    hermes::exit(ExitCode::Success);
}

hermes::main!(entry);
