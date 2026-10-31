//! Every command the shell can have, against what's really there: a disk, modules, logging and
//! statistics. See `shell_commands.session`.
#![no_std]
#![no_main]

extern crate alloc;

use hermes::shell::Shell;
use hermes::sync::Semaphore;
use hermes::time::Timeout;
use hermes::{Arch, Cpu, ExitCode, fs, println, storage, test};

hermes::log_module!(chatter, Debug);

static DONE: Semaphore = Semaphore::new(0, 1);
static POKED: Semaphore = Semaphore::new(0, 1);

hermes::stats_group!(WIDGET, "widget", { made: counter });

fn poke(_shell: &mut Shell, _args: &[&str]) -> Result<(), i32> {
    POKED.give();
    Ok(())
}

hermes::shell_cmd!("test poke", help = "Logs, once something's been typed", handler = poke);

fn say(_shell: &mut Shell, _args: &[&str]) -> Result<(), i32> {
    hermes::log_debug!("a debug message");
    hermes::log_info!("an info message");
    hermes::log_error!("an error message");
    // So that it's known where they'll appear.
    hermes::log::flush();
    Ok(())
}

hermes::shell_cmd!("test say", help = "Logs at three levels", handler = say);

/// A module runs below the shell, and needs a moment to get as far as naming its service.
fn await_service(_shell: &mut Shell, args: &[&str]) -> Result<(), i32> {
    loop {
        let mut found = false;
        hermes::ipc::for_each_service(|name| found |= name == args[0].as_bytes());
        if found {
            return Ok(());
        }
        hermes::thread::sleep(1);
    }
}

hermes::shell_cmd!(
    "test await",
    usage = "<service>",
    args = 1..=1,
    help = "Waits for a service",
    handler = await_service
);

fn done(_shell: &mut Shell, _args: &[&str]) -> Result<(), i32> {
    DONE.give();
    Ok(())
}

hermes::shell_cmd!("test done", help = "Ends the test", handler = done);

fn logger() {
    loop {
        POKED.take(Timeout::Forever).unwrap();
        while hermes::shell::typed_length() < 4 {
            hermes::thread::sleep(1);
        }
        hermes::log_error!("logged while typing");
        hermes::log::flush();
    }
}

hermes::thread!(LOGGER, stack = 8192, priority = 10, logger);

fn entry() {
    test::begin("shell_commands", 1);
    let mut disk = storage::ram_disk(1024 * 1024);
    fs::format(&mut disk).unwrap();
    fs::mount("ram", disk).unwrap();
    fs::write("/ram/SEEN.TXT", b"on the disk\nand a\x1b[2Jtrap").unwrap();
    hermes::stat_inc!(WIDGET::made);
    LOGGER.start();
    println!("ready");
    DONE.take(Timeout::Forever).unwrap();
    test::case("the_files_are_as_the_commands_left_them", || {
        assert_eq!(fs::read("/ram/DIR/B.TXT").unwrap(), b"written by a command\n");
        assert_eq!(fs::read("/ram/A.TXT"), Err(fs::FsError::NotFound));
    });
    test::finish(1);
    Cpu::exit(ExitCode::Success)
}

hermes::main!(entry);
