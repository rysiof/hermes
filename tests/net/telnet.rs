//! The shell over telnet, `SHELL_BACKEND_TELNET`, from the host through QEMU's hostfwd: `tools/net_peer` runs a
//! session with a telnet client of its own, which checks the options negotiated, a doubled 255 and CR NUL and
//! CR LF in what it types, and then one with nc, which knows nothing of telnet. Each runs `telnet_test`, below,
//! whose answer only this image gives.
#![no_std]
#![no_main]

use core::fmt::Write as _;
use hermes::shell::Shell;

include!("common.rs");

const TELNET_PORT: u16 = 23;

fn telnet_test(shell: &mut Shell, args: &[&str]) -> Result<(), i32> {
    writeln!(shell, "pong {}", args[0]).map_err(|_| -1)
}

hermes::shell_cmd!(
    "telnet_test",
    usage = "<word>",
    args = 1..=1,
    help = "Answers pong",
    handler = telnet_test
);

fn session(mode: &str, word: &str) {
    let mut question = [0; 64];
    let question = format_into(&mut question, format_args!("telnet {TELNET_PORT} {mode} {word}"));
    let mut answer = [0; 1024];
    let verdict = ask(question, &mut answer);
    assert_eq!(verdict, "ok", "{mode}");
}

hermes::ktest! {
    fn a_telnet_client_negotiates_and_runs_a_command() {
        // Up, with an address, before the host connects in.
        let _ = interface();
        session("negotiate", "first");
        // A second connection, after the first has gone, gets a shell of its own.
        session("negotiate", "second");
    }

    fn nc_runs_a_command_with_no_telnet_at_all() {
        session("nc", "third");
    }
}

hermes::ktest_main!("telnet");
