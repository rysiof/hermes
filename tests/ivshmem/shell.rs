//! The shell's `ivshmem` (`IVSHMEM_SHELL`), typed by the runner: see `shell.session`. This machine is alone with
//! the doorbell's server, so its ID is the first, and it's itself that it rings.
#![no_std]
#![no_main]

use hermes::shell::Shell;
use hermes::sync::Semaphore;
use hermes::time::Timeout;
use hermes::{ExitCode, test};

static DONE: Semaphore = Semaphore::new(0, 1);

hermes::shell_group!("test", help = "For this test");

fn ring(_shell: &mut Shell, _args: &[&str]) -> Result<(), i32> {
    let ivshmem = hermes::ivshmem::get("ivshmem0").ok_or(-19)?;
    let before = ivshmem.rings();
    ivshmem.int_peer(ivshmem.id(), 1).map_err(|_| -22)?;
    let deadline = hermes::time::uptime_millis() + 10_000;
    while ivshmem.rings() == before {
        if hermes::time::uptime_millis() > deadline {
            return Err(-110);
        }
        hermes::time::sleep(1);
    }
    Ok(())
}

hermes::shell_cmd!("test ring", help = "Rings this machine's own vector 1", handler = ring);

fn done(_shell: &mut Shell, _args: &[&str]) -> Result<(), i32> {
    DONE.give();
    Ok(())
}

hermes::shell_cmd!("test done", help = "Ends the test", handler = done);

fn entry() {
    test::begin("ivshmem_shell", 1);
    DONE.take(Timeout::Forever).unwrap();
    test::case("rung_as_often_as_the_shell_said", || {
        assert_eq!(hermes::ivshmem::get("ivshmem0").unwrap().rings(), 1);
    });
    test::finish(1);
    hermes::exit(ExitCode::Success)
}

hermes::main!(entry);
