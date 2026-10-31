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

use crate::console::input;
use crate::lock::{KCell, KernelGuard, Token};
use crate::time::Timeout;
use core::fmt::{self, Write};
use core::sync::atomic::{AtomicUsize, Ordering::Relaxed};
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

/// What's been typed so far, and where it stands on the screen. Reached with interrupts masked,
/// because printing can come from anywhere and has to work around it.
static STATE: KCell<Overlay<LINE, HISTORY>> = KCell::new(Overlay::new(hermes_config::SHELL_PROMPT));

/// How long the line being typed is, for those who need to know if something's in progress.
static TYPED: AtomicUsize = AtomicUsize::new(0);

struct Wire;

impl Output for Wire {
    fn put(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            CONSOLE.putc(byte);
        }
    }
}

/// Takes the prompt away if it's showing, ahead of something being printed.
pub(crate) fn before_output(token: &mut Token) {
    STATE.get(token).begin_output(&mut Wire);
}

/// Puts the prompt back if that's possible now, given the last thing written.
pub(crate) fn after_output(token: &mut Token, last: Option<u8>) {
    STATE.get(token).end_output(last, &mut Wire);
}

/// How long the line being typed is right now. Zero while a command runs.
pub fn typed_length() -> usize {
    TYPED.load(Relaxed)
}

const OUTPUT_LINE: usize = 160;

/// What a command writes to. Output goes out a line at a time, so nothing else can get into the
/// middle of one, unless it's longer than this can hold.
pub struct Shell {
    pending: [u8; OUTPUT_LINE],
    length: usize,
    /// The last thing to go out didn't end a line, so the next is part of the same one.
    in_line: bool,
}

impl Shell {
    const fn new() -> Self {
        Self {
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
        let mut guard = KernelGuard::lock();
        let state = STATE.get(&mut guard.token);
        state.begin_output(&mut Wire);
        if !self.in_line {
            state.break_line(&mut Wire);
        }
        Wire.put(bytes);
        let last = bytes.last().copied();
        state.end_output(last, &mut Wire);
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
    let tokens = &args[..count];
    let result = match command::lookup(table(), tokens) {
        Lookup::Empty => Ok(()),
        Lookup::Group(words) => help_for(shell, &tokens[..words]),
        Lookup::Unknown(at) => {
            let _ = writeln!(shell, "no such command: {}. See `help`.", tokens[at]);
            Ok(())
        }
        Lookup::Run(found, from) => run(shell, found, tokens, from),
    };
    if let Err(code) = result {
        let _ = writeln!(shell, "failed: {}", code);
    }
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
fn complete() {
    let mut guard = KernelGuard::lock();
    let state = STATE.get(&mut guard.token);
    let mut before = [0; LINE];
    let length = state.editor.before_cursor().len();
    before[..length].copy_from_slice(state.editor.before_cursor());
    let before = &before[..length];
    let completion = command::complete(table(), before);
    match completion.matches {
        0 => Wire.put(b"\x07"),
        1 => {
            state.insert(completion.common.as_bytes(), &mut Wire);
            state.insert(b" ", &mut Wire);
        }
        _ if completion.common.is_empty() => {
            // Leaves the line as it stands, and draws it afresh below the choices.
            state.begin_list(&mut Wire);
            let mut first = true;
            command::for_each_candidate(table(), before, |word| {
                if !core::mem::take(&mut first) {
                    Wire.put(b"  ");
                }
                Wire.put(word.as_bytes());
            });
            Wire.put(b"\r\n");
            state.end_output(Some(b'\n'), &mut Wire);
        }
        _ => state.insert(completion.common.as_bytes(), &mut Wire),
    }
}

fn start_editing() {
    let mut guard = KernelGuard::lock();
    STATE.get(&mut guard.token).start_editing(&mut Wire);
}

fn shell_main() {
    let mut shell = Shell::new();
    let mut line = [0; LINE];
    start_editing();
    loop {
        let byte = input::read(Timeout::Forever).expect("waiting forever can't fail");
        let event = {
            let mut guard = KernelGuard::lock();
            let state = STATE.get(&mut guard.token);
            let event = state.feed(byte, &mut Wire);
            TYPED.store(state.editor.line().len(), Relaxed);
            event
        };
        match event {
            Event::None => {}
            Event::Complete => {
                complete();
                let mut guard = KernelGuard::lock();
                TYPED.store(STATE.get(&mut guard.token).editor.line().len(), Relaxed);
            }
            Event::Line => {
                let length = {
                    let mut guard = KernelGuard::lock();
                    let state = STATE.get(&mut guard.token);
                    state.stop_editing();
                    state.editor.take_line(&mut line).len()
                };
                TYPED.store(0, Relaxed);
                execute(&mut shell, &mut line[..length]);
                shell.flush();
                shell.in_line = false;
                start_editing();
            }
        }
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
