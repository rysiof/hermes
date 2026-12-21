//! A command shell on the console, on its own thread. Optional: `CONFIG_SHELL`.
//!
//! ```ignore
//! fn greet(shell: &mut Shell, args: &[&str]) -> Result<(), i32> {
//!     writeln!(shell, "hello, {}", args[0]).map_err(|_| -1)
//! }
//! hermes::shell_cmd!("greet", usage = "<name>", args = 1..=1, help = "Says hello", handler = greet);
//! hermes::shell_cmd!("net stats", help = "Shows the numbers", handler = stats);  // a subcommand
//! hermes::shell_group!("net", help = "The network");                             // only for its help
//! ```
//!
//! **There's no login.** Anyone who can reach the serial port can run every command in the image,
//! as the kernel. So those that can do harm are in the image only by choice, one symbol each:
//! `CONFIG_SHELL_CMD_REBOOT`, `CONFIG_SHELL_CMD_FS_WRITE`, `CONFIG_SHELL_CMD_MODULE_LOAD`.
//!
//! The logic is in `hermes_kcore::shell`. What's here is the console, the linker section and the
//! commands. Everything that's printed goes through [`before_output`] and [`after_output`], with
//! interrupts masked as for any console output, which keeps the prompt and the line being typed apart
//! from what other threads and interrupts print.

mod commands;
#[cfg(CONFIG_SSH_SERVER)]
pub mod ssh;
#[cfg(CONFIG_SHELL_BACKEND_TELNET)]
pub mod telnet;

use crate::console::input;
use crate::lock::{KCell, KernelGuard, Token};
use crate::time::Timeout;
use core::fmt::{self, Write};
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use hermes_drivers::serial::{CONSOLE, Uart};
use hermes_kcore::shell::command::{self, Lookup};
use hermes_kcore::shell::editor::Event;
use hermes_kcore::shell::overlay::Overlay;
use hermes_kcore::shell::{Output, parse};

pub use hermes_kcore::shell::parse::parse_u32;

const LINE: usize = hermes_config::SHELL_LINE_SIZE as usize;
const HISTORY: usize = hermes_config::SHELL_HISTORY_SIZE as usize;
const MAX_ARGS: usize = hermes_config::SHELL_MAX_ARGS as usize;

/// What a command is given to run: where to write, and what came after its name. An error is reported
/// with its number.
pub type Handler = fn(&mut Shell, &[&str]) -> Result<(), i32>;
/// A command in the linker section, from `shell_cmd!` or `shell_group!`.
pub type Record = command::Command<Handler>;

/// Where a shell runs: the console, or a telnet connection. Each has its own line and history.
pub(crate) struct Port {
    /// What's been typed so far, and where it stands on the screen. Reached with interrupts masked,
    /// because printing can come from anywhere and has to work around it.
    state: KCell<Overlay<LINE, HISTORY>>,
    /// How long the line being typed is, for those who need to know if something's in progress.
    typed: AtomicUsize,
    /// Puts bytes out, with interrupts masked, so it can't wait.
    put: fn(&[u8]),
    /// Sends what `put` held back, once they're unmasked: a connection's send can wait.
    drain: fn(),
    /// Whether what's typed is echoed: a telnet client may ask for it not to be.
    echo: AtomicBool,
}

impl Port {
    pub(crate) const fn new(put: fn(&[u8]), drain: fn()) -> Self {
        Self {
            state: KCell::new(Overlay::new(hermes_config::SHELL_PROMPT)),
            typed: AtomicUsize::new(0),
            put,
            drain,
            echo: AtomicBool::new(true),
        }
    }

    /// Echoes what's typed, or not, as Zephyr's `shell_echo_set`. Prompts and what commands print still go out.
    #[cfg(any(CONFIG_SHELL_BACKEND_TELNET, CONFIG_SSH_SERVER))]
    pub(crate) fn set_echo(&self, on: bool) {
        self.echo.store(on, Relaxed);
    }

    /// Forgets the line being typed and the history, for a new session.
    #[cfg(any(CONFIG_SHELL_BACKEND_TELNET, CONFIG_SSH_SERVER))]
    pub(crate) fn reset(&self) {
        let mut guard = KernelGuard::lock();
        *self.state.get(&mut guard.token) = Overlay::new(hermes_config::SHELL_PROMPT);
        self.typed.store(0, Relaxed);
        self.echo.store(true, Relaxed);
    }
}

fn console_put(bytes: &[u8]) {
    for &byte in bytes {
        CONSOLE.putc(byte);
    }
}

static CONSOLE_PORT: Port = Port::new(console_put, || {});

struct Wire(&'static Port);

/// Where a keystroke's echo goes when there's to be none.
struct Quiet;

impl Output for Quiet {
    fn put(&mut self, _: &[u8]) {}
}

impl Output for Wire {
    fn put(&mut self, bytes: &[u8]) {
        (self.0.put)(bytes);
    }
}

/// Takes the prompt away if it's showing, ahead of something being printed on the console.
pub(crate) fn before_output(token: &mut Token) {
    CONSOLE_PORT.state.get(token).begin_output(&mut Wire(&CONSOLE_PORT));
}

/// Puts the prompt back if that's possible now, given the last thing written.
pub(crate) fn after_output(token: &mut Token, last: Option<u8>) {
    CONSOLE_PORT.state.get(token).end_output(last, &mut Wire(&CONSOLE_PORT));
}

/// How long the line being typed on the console is right now. Zero while a command runs.
pub fn typed_length() -> usize {
    CONSOLE_PORT.typed.load(Relaxed)
}

const OUTPUT_LINE: usize = 160;

/// What a command writes to. Output goes out a line at a time, so nothing else can get into the
/// middle of one, unless it's longer than this can hold.
pub struct Shell {
    port: &'static Port,
    pending: [u8; OUTPUT_LINE],
    length: usize,
    /// The last thing to go out didn't end a line, so the next is part of the same one.
    in_line: bool,
}

impl Shell {
    const fn new(port: &'static Port) -> Self {
        Self {
            port,
            pending: [0; OUTPUT_LINE],
            length: 0,
            in_line: false,
        }
    }

    fn flush(&mut self) {
        if self.length == 0 {
            return;
        }
        let bytes = &self.pending[..self.length];
        let mut wire = Wire(self.port);
        let last = bytes.last().copied();
        {
            let mut guard = KernelGuard::lock();
            let state = self.port.state.get(&mut guard.token);
            state.begin_output(&mut wire);
            if !self.in_line {
                state.break_line(&mut wire);
            }
            wire.put(bytes);
            state.end_output(last, &mut wire);
        }
        (self.port.drain)();
        self.in_line = last != Some(b'\n');
        self.length = 0;
    }

    fn push(&mut self, byte: u8) {
        if self.length == OUTPUT_LINE {
            self.flush();
        }
        self.pending[self.length] = byte;
        self.length += 1;
    }

    /// Writes bytes from elsewhere, such as a file's. Control characters could rewrite the screen or
    /// reprogram a terminal, and those and whatever isn't ASCII come out as `.`.
    pub fn write_untrusted(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            match byte {
                b'\n' => {
                    self.push(b'\r');
                    self.push(b'\n');
                    self.flush();
                }
                b' '..=b'~' | b'\t' => self.push(byte),
                _ => self.push(b'.'),
            }
        }
    }
}

impl Write for Shell {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        for &byte in text.as_bytes() {
            if byte == b'\n' {
                self.push(b'\r');
                self.push(b'\n');
                self.flush();
            } else {
                self.push(byte);
            }
        }
        Ok(())
    }
}

/// A host link only defines a section's bounds if the section exists, so there's always one record,
/// with no name, which nothing can ask for.
#[used]
#[unsafe(link_section = "hermes_shell_cmds")]
static SENTINEL: Record = Record {
    path: "",
    help: "",
    usage: "",
    min_args: 0,
    max_args: 0,
    handler: None,
};

unsafe extern "C" {
    // Only the addresses matter, so the type is an opaque placeholder.
    static __start_hermes_shell_cmds: u8;
    static __stop_hermes_shell_cmds: u8;
}

fn table() -> &'static [Record] {
    // SAFETY: the linker brackets the section, which holds only `Record`s from the macros below.
    unsafe {
        let start = (&raw const __start_hermes_shell_cmds).cast::<Record>();
        let end = (&raw const __stop_hermes_shell_cmds).cast::<Record>();
        core::slice::from_raw_parts(start, end.offset_from(start) as usize)
    }
}

/// Writes the help for what these words name, in the form `kernel uptime`.
fn help_for(shell: &mut Shell, words: &[&str]) -> Result<(), i32> {
    command::write_help(table(), words, shell).map_err(|_| -1)
}

/// Finds what a line asks for and runs it.
fn execute(shell: &mut Shell, line: &mut [u8]) {
    let mut args = [""; MAX_ARGS];
    let count = match parse::split(line, &mut args) {
        Ok(count) => count,
        Err(error) => {
            // There's nothing to do about a failure to write to the console.
            let _ = writeln!(shell, "can't read that line: {:?}", error);
            return;
        }
    };
    if let Err(code) = execute_tokens(shell, &args[..count])
        && code != NO_SUCH_COMMAND
    {
        let _ = writeln!(shell, "failed: {}", code);
    }
}

/// Runs one line on `port`, as SSH's `exec` does: what the command returned, 0 for success, and 127 for no such
/// command, as a POSIX shell says.
#[cfg(CONFIG_SSH_SERVER)]
pub(crate) fn run_line(port: &'static Port, line: &mut [u8]) -> i32 {
    let mut shell = Shell::new(port);
    let mut args = [""; MAX_ARGS];
    let status = match parse::split(line, &mut args) {
        Ok(count) => match execute_tokens(&mut shell, &args[..count]) {
            Ok(()) => 0,
            Err(NO_SUCH_COMMAND) => 127,
            Err(code) => {
                let _ = writeln!(shell, "failed: {}", code);
                code.unsigned_abs().clamp(1, 255) as i32
            }
        },
        Err(error) => {
            let _ = writeln!(shell, "can't read that line: {:?}", error);
            2
        }
    };
    shell.flush();
    status
}

/// What [`execute_tokens`] says of a command it hasn't got, which has said so itself.
const NO_SUCH_COMMAND: i32 = i32::MIN;

/// Runs what `tokens` name, saying what the command returned.
fn execute_tokens(shell: &mut Shell, tokens: &[&str]) -> Result<(), i32> {
    match command::lookup(table(), tokens) {
        Lookup::Empty => Ok(()),
        Lookup::Group(words) => help_for(shell, &tokens[..words]),
        Lookup::Unknown(at) => {
            let _ = writeln!(shell, "no such command: {}. See `help`.", tokens[at]);
            // Said already, so not said again as a failure.
            Err(NO_SUCH_COMMAND)
        }
        Lookup::Run(found, from) => run(shell, found, tokens, from),
    }
}

/// What a command run by [`exec`] prints, kept rather than shown.
#[cfg(CONFIG_MCUMGR_GRP_SHELL)]
mod capture {
    use crate::lock::{KCell, KernelGuard};

    pub(super) const SIZE: usize = hermes_config::SHELL_BACKEND_DUMMY_BUF_SIZE as usize;

    pub(super) struct Captured {
        pub(super) bytes: [u8; SIZE],
        pub(super) length: usize,
    }

    pub(super) static CAPTURED: KCell<Captured> = KCell::new(Captured {
        bytes: [0; SIZE],
        length: 0,
    });

    /// Keeps what fits; the rest of a long answer is lost, as it is with Zephyr's dummy backend.
    pub(super) fn put(bytes: &[u8]) {
        let mut guard = KernelGuard::lock();
        let captured = CAPTURED.get(&mut guard.token);
        let room = SIZE - captured.length;
        let kept = bytes.len().min(room);
        captured.bytes[captured.length..captured.length + kept].copy_from_slice(&bytes[..kept]);
        captured.length += kept;
    }
}

#[cfg(CONFIG_MCUMGR_GRP_SHELL)]
static CAPTURE_PORT: Port = Port::new(capture::put, || {});

/// Runs a command as MCUmgr's shell group does, with what it prints kept in `out`, as far as that goes: Zephyr's
/// `shell_execute_cmd` on its dummy backend. Says how much was kept, and what the command returned, 0 for
/// success. One at a time: MCUmgr's requests are.
#[cfg(CONFIG_MCUMGR_GRP_SHELL)]
pub(crate) fn exec(argv: &[&str], out: &mut [u8]) -> (usize, i32) {
    {
        let mut guard = KernelGuard::lock();
        capture::CAPTURED.get(&mut guard.token).length = 0;
    }
    let mut shell = Shell::new(&CAPTURE_PORT);
    let ret = match execute_tokens(&mut shell, argv) {
        Ok(()) => 0,
        // Zephyr's shell says -ENOEXEC for a command it hasn't got.
        Err(NO_SUCH_COMMAND) => -8,
        Err(code) => code,
    };
    shell.flush();
    let mut guard = KernelGuard::lock();
    let captured = capture::CAPTURED.get(&mut guard.token);
    let length = captured.length.min(out.len());
    out[..length].copy_from_slice(&captured.bytes[..length]);
    (length, ret)
}

fn run(shell: &mut Shell, found: &'static Record, tokens: &[&str], from: usize) -> Result<(), i32> {
    let arguments = &tokens[from..];
    if arguments.iter().any(|a| *a == "--help" || *a == "-h") {
        return help_for(shell, &tokens[..from]);
    }
    if !command::arguments_fit(found, arguments.len()) {
        let _ = command::write_usage(found, shell);
        return Ok(());
    }
    match found.handler {
        Some(handler) => handler(shell, arguments),
        None => Ok(()),
    }
}

/// Tab: adds what's certain, and shows the choices if nothing is.
fn complete(port: &'static Port) {
    let mut guard = KernelGuard::lock();
    let state = port.state.get(&mut guard.token);
    let mut wire = Wire(port);
    let mut before = [0; LINE];
    let length = state.editor.before_cursor().len();
    before[..length].copy_from_slice(state.editor.before_cursor());
    let before = &before[..length];
    let completion = command::complete(table(), before);
    match completion.matches {
        0 => wire.put(b"\x07"),
        1 => {
            state.insert(completion.common.as_bytes(), &mut wire);
            state.insert(b" ", &mut wire);
        }
        _ if completion.common.is_empty() => {
            // Leaves the line as it stands, and draws it afresh below the choices.
            state.begin_list(&mut wire);
            let mut first = true;
            command::for_each_candidate(table(), before, |word| {
                if !core::mem::take(&mut first) {
                    wire.put(b"  ");
                }
                wire.put(word.as_bytes());
            });
            wire.put(b"\r\n");
            state.end_output(Some(b'\n'), &mut wire);
        }
        _ => state.insert(completion.common.as_bytes(), &mut wire),
    }
}

fn start_editing(port: &'static Port) {
    {
        let mut guard = KernelGuard::lock();
        port.state.get(&mut guard.token).start_editing(&mut Wire(port));
    }
    (port.drain)();
}

/// A shell on a port, a byte at a time, from whatever reads its input.
pub(crate) struct Session {
    shell: Shell,
    line: [u8; LINE],
}

impl Session {
    pub(crate) const fn new(port: &'static Port) -> Self {
        Self {
            shell: Shell::new(port),
            line: [0; LINE],
        }
    }

    /// Shows the prompt.
    pub(crate) fn start(&mut self) {
        start_editing(self.shell.port);
    }

    /// Takes a byte that was typed, and runs the line if that ended it.
    pub(crate) fn feed(&mut self, byte: u8) {
        let port = self.shell.port;
        let event = {
            let mut guard = KernelGuard::lock();
            let state = port.state.get(&mut guard.token);
            let event = if port.echo.load(Relaxed) {
                state.feed(byte, &mut Wire(port))
            } else {
                state.feed(byte, &mut Quiet)
            };
            port.typed.store(state.editor.line().len(), Relaxed);
            event
        };
        (port.drain)();
        match event {
            Event::None => {}
            Event::Complete => {
                complete(port);
                {
                    let mut guard = KernelGuard::lock();
                    port.typed
                        .store(port.state.get(&mut guard.token).editor.line().len(), Relaxed);
                }
                (port.drain)();
            }
            Event::Line => {
                let length = {
                    let mut guard = KernelGuard::lock();
                    let state = port.state.get(&mut guard.token);
                    state.stop_editing();
                    state.editor.take_line(&mut self.line).len()
                };
                port.typed.store(0, Relaxed);
                execute(&mut self.shell, &mut self.line[..length]);
                self.shell.flush();
                self.shell.in_line = false;
                start_editing(port);
            }
        }
    }
}

fn shell_main() {
    let mut session = Session::new(&CONSOLE_PORT);
    session.start();
    loop {
        let byte = input::read(Timeout::Forever).expect("waiting forever can't fail");
        session.feed(byte);
    }
}

crate::thread!(
    THREAD,
    stack = hermes_config::SHELL_STACK_SIZE as usize,
    priority = hermes_config::SHELL_PRIORITY as u8,
    shell_main
);

fn start() -> Result<(), i32> {
    THREAD.start();
    Ok(())
}

// When everything else has had its chance to start, so that its output isn't in the way of the first
// prompt. Main goes ahead of the shell, by priority, by default.
hermes_kcore::sys_init!(start, Application, u32::MAX);

/// Adds a command, whose path is its words: `"device list"`.
///
/// ```ignore
/// hermes::shell_cmd!("fs cat", usage = "<path>", args = 1..=1, help = "Prints a file", handler = cat);
/// ```
#[macro_export]
macro_rules! shell_cmd {
    ($path:literal, usage = $usage:literal, args = $min:literal..=$max:literal, help = $help:literal, handler = $handler:path $(,)?) => {
        const _: () = {
            #[used]
            #[unsafe(link_section = "hermes_shell_cmds")]
            static RECORD: $crate::shell::Record = $crate::shell::Record {
                path: $path,
                help: $help,
                usage: $usage,
                min_args: $min,
                max_args: $max,
                handler: Some($handler),
            };
        };
    };
    ($path:literal, help = $help:literal, handler = $handler:path $(,)?) => {
        $crate::shell_cmd!($path, usage = "", args = 0..=0, help = $help, handler = $handler);
    };
}

/// Gives a group of commands something to say for itself in the help. Not needed for it to exist.
#[macro_export]
macro_rules! shell_group {
    ($path:literal, help = $help:literal $(,)?) => {
        const _: () = {
            #[used]
            #[unsafe(link_section = "hermes_shell_cmds")]
            static RECORD: $crate::shell::Record = $crate::shell::Record {
                path: $path,
                help: $help,
                usage: "",
                min_args: 0,
                max_args: 0,
                handler: None,
            };
        };
    };
}
