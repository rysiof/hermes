//! Rebooting from the prompt, by what's only in the image by choice, with QEMU's own log as a witness
//! that the machine really did reset, and the shell coming back afterwards.
#![no_std]
#![no_main]

use core::fmt::Write;
use hermes::shell::Shell;
use hermes::sync::Semaphore;
use hermes::time::Timeout;
use hermes::{Arch, Cpu, ExitCode, boot, println, test};

static DONE: Semaphore = Semaphore::new(0, 1);

fn how(shell: &mut Shell, _args: &[&str]) -> Result<(), i32> {
    writeln!(shell, "{:?} {:?} {}", boot::kind(), boot::reason(), boot::warm_boots()).map_err(|_| -1)
}

hermes::shell_cmd!("test how", help = "Says how this boot came about", handler = how);

fn done(_shell: &mut Shell, _args: &[&str]) -> Result<(), i32> {
    DONE.give();
    Ok(())
}

hermes::shell_cmd!("test done", help = "Ends the test", handler = done);

fn entry() {
    if boot::reason() == boot::BootReason::PowerOn {
        test::begin("shell_reboot", 1);
    } else {
        test::resume();
    }
    // A firmware may have left a line unfinished, and this is what the session waits for.
    println!("\nbooted");
    DONE.take(Timeout::Forever).unwrap();
    test::case("the_shell_came_back_after_both_resets", || {
        assert_eq!(boot::reason(), boot::BootReason::SoftwareCold);
    });
    test::finish(1);
    Cpu::exit(ExitCode::Success)
}

hermes::main!(entry);
