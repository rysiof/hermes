//! A shell session through each board's real serial input, typed by the test runner and judged by
//! what a terminal would then show: see `shell.session`. What's here is the other side of it: commands
//! to exercise the shell with, and a thread that prints while someone's typing.
#![no_std]
#![no_main]

use core::fmt::Write;
use hermes::irq;
use hermes::shell::{self, Shell, parse_u32};
use hermes::sync::Semaphore;
use hermes::time::Timeout;
use hermes::{Arch, Cpu, ExitCode, print, println, test};

static DONE: Semaphore = Semaphore::new(0, 1);
static POKED: Semaphore = Semaphore::new(0, 1);
static INTERRUPT_ME: Semaphore = Semaphore::new(0, 1);

hermes::shell_group!("test", help = "For this test");

fn args(shell: &mut Shell, args: &[&str]) -> Result<(), i32> {
    for argument in args {
        writeln!(shell, "[{}]", argument).map_err(|_| -1)?;
    }
    Ok(())
}

hermes::shell_cmd!(
    "test args",
    usage = "[word...]",
    args = 0..=4,
    help = "Says what it was given",
    handler = args
);

fn two(shell: &mut Shell, _args: &[&str]) -> Result<(), i32> {
    writeln!(shell, "got two").map_err(|_| -1)
}

hermes::shell_cmd!(
    "test two",
    usage = "<a> <b>",
    args = 2..=2,
    help = "Takes exactly two",
    handler = two
);

fn failing(_shell: &mut Shell, args: &[&str]) -> Result<(), i32> {
    Err(args.first().and_then(|a| parse_u32(a)).unwrap_or(7) as i32)
}

hermes::shell_cmd!(
    "test fail",
    usage = "[number]",
    args = 0..=1,
    help = "Fails",
    handler = failing
);

fn untrusted(shell: &mut Shell, _args: &[&str]) -> Result<(), i32> {
    shell.write_untrusted(b"a\x1b[2Jb\xff\x07c\n");
    Ok(())
}

hermes::shell_cmd!(
    "test bytes",
    help = "Prints what could upset a terminal",
    handler = untrusted
);

fn long(shell: &mut Shell, _args: &[&str]) -> Result<(), i32> {
    for _ in 0..200 {
        write!(shell, "x").map_err(|_| -1)?;
    }
    writeln!(shell).map_err(|_| -1)
}

hermes::shell_cmd!("test long", help = "Prints a line too long to hold", handler = long);

fn poke(_shell: &mut Shell, _args: &[&str]) -> Result<(), i32> {
    POKED.give();
    Ok(())
}

hermes::shell_cmd!(
    "test poke",
    help = "Starts printing once something's been typed",
    handler = poke
);

/// Something else prints while a command is half way through a line. The line goes out whole.
fn half_a_line(shell: &mut Shell, _args: &[&str]) -> Result<(), i32> {
    write!(shell, "a command's ").map_err(|_| -1)?;
    INTERRUPT_ME.give();
    hermes::thread::sleep(5);
    writeln!(shell, "whole line").map_err(|_| -1)
}

hermes::shell_cmd!("test line", help = "Has its line printed around", handler = half_a_line);

fn interloper() {
    loop {
        INTERRUPT_ME.take(Timeout::Forever).unwrap();
        println!("an interloper");
    }
}

hermes::thread!(INTERLOPER, stack = 4096, priority = 11, interloper);

fn done(_shell: &mut Shell, _args: &[&str]) -> Result<(), i32> {
    DONE.give();
    Ok(())
}

hermes::shell_cmd!("test done", help = "Ends the test", handler = done);

fn on_soft_interrupt() {
    println!("from an interrupt");
}

fn printer() {
    loop {
        POKED.take(Timeout::Forever).unwrap();
        // So that it's certain to be in the middle of what's being typed.
        while shell::typed_length() < 4 {
            hermes::thread::sleep(1);
        }
        println!("from another thread");
        print!("in ");
        print!("pieces\n");
        irq::raise_soft();
        hermes::thread::sleep(1);
        println!("finished");
    }
}

hermes::thread!(PRINTER, stack = 4096, priority = 10, printer);

fn entry() {
    test::begin("shell", 1);
    irq::connect(irq::SOFT_LINE, 1, on_soft_interrupt).unwrap();
    PRINTER.start();
    INTERLOPER.start();
    DONE.take(Timeout::Forever).unwrap();
    test::case("nothing_got_lost_on_the_way_in", || {
        let stats = hermes::console::input::stats();
        assert!(stats.interrupts > 0);
        assert!(stats.received > 100);
        assert_eq!(stats.dropped, 0);
        assert_eq!(shell::typed_length(), 0);
    });
    test::finish(1);
    Cpu::exit(ExitCode::Success)
}

hermes::main!(entry);
