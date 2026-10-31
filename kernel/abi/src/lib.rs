//! What the kernel and code running outside it agree on: system call numbers, error codes
//! and the structures that cross the boundary. It has no dependencies, because loaded
//! modules build against it too, and nothing here may change meaning without bumping
//! [`ABI_VERSION`].
#![no_std]

/// Refused by the loader if a module was built against another version.
pub const ABI_VERSION: u32 = 2;

/// System call numbers.
pub mod sys {
    pub const EXIT: usize = 0;
    pub const YIELD: usize = 1;
    pub const SLEEP_MS: usize = 2;
    pub const CONSOLE_WRITE: usize = 3;
    pub const UPTIME_TICKS: usize = 4;
    pub const THREAD_ID: usize = 5;
    pub const SEM_TAKE: usize = 6;
    pub const SEM_GIVE: usize = 7;
    pub const SERVICE_REGISTER: usize = 8;
    pub const SERVICE_LOOKUP: usize = 9;
    pub const IPC_CALL: usize = 10;
    pub const IPC_RECEIVE: usize = 11;
    pub const IPC_REPLY: usize = 12;
    pub const FUTEX_WAIT: usize = 13;
    pub const FUTEX_WAKE: usize = 14;
    pub const EVENT_POST: usize = 15;
    pub const EVENT_CLEAR: usize = 16;
    pub const EVENT_WAIT: usize = 17;
    pub const MSGQ_PUT: usize = 18;
    pub const MSGQ_GET: usize = 19;
    /// Logging and its kin start here, leaving room below for what's added elsewhere.
    pub const LOG_WRITE: usize = 32;
    /// Publishes to a zbus channel by handle: `(handle, message, length, timeout_ms)`. A message
    /// that some observer had no room for is published, and this returns `NoResources`.
    pub const ZBUS_PUBLISH: usize = 40;
    /// Reads a zbus channel's message by handle: `(handle, buffer, length, timeout_ms)`.
    pub const ZBUS_READ: usize = 41;
}

/// Why a system call failed. On the wire it's the negated value, as a `usize`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(usize)]
pub enum Error {
    /// A pointer or length didn't lie entirely within what the caller may access.
    BadAddress = 1,
    /// No such system call.
    NoSuchCall = 2,
    /// A handle that isn't valid in the caller's domain, or is the wrong kind.
    BadHandle = 3,
    /// An argument is out of range.
    Invalid = 4,
    /// The timeout ran out, or it was zero and the call would have blocked.
    TimedOut = 5,
    /// No service has that name.
    NotFound = 6,
    /// A service of that name already exists.
    AlreadyExists = 7,
    /// The service went away before replying.
    ServiceGone = 8,
    /// A fixed-size table is full, or there's no memory.
    NoResources = 9,
    /// A message doesn't fit the buffer it's going to.
    TooBig = 10,
    /// A futex word didn't hold the value the caller expected, so it didn't wait.
    Again = 11,
}

impl Error {
    pub const fn to_wire(self) -> usize {
        (self as usize).wrapping_neg()
    }

    /// Splits a system call's return value into a result.
    pub const fn from_wire(value: usize) -> Result<usize, Error> {
        let code = value.wrapping_neg();
        Err(match code {
            1 => Error::BadAddress,
            2 => Error::NoSuchCall,
            3 => Error::BadHandle,
            4 => Error::Invalid,
            5 => Error::TimedOut,
            6 => Error::NotFound,
            7 => Error::AlreadyExists,
            8 => Error::ServiceGone,
            9 => Error::NoResources,
            10 => Error::TooBig,
            11 => Error::Again,
            _ => return Ok(value),
        })
    }
}

/// A timeout argument meaning "wait as long as it takes".
pub const WAIT_FOREVER: usize = usize::MAX;

/// A request and where its reply goes, as passed to [`sys::IPC_CALL`].
#[derive(Clone, Copy, Debug)]
#[repr(C)]
pub struct IpcCall {
    pub request: *const u8,
    pub request_len: usize,
    pub reply: *mut u8,
    pub reply_capacity: usize,
}

/// What [`sys::IPC_RECEIVE`] tells a service about the request it now holds.
#[derive(Clone, Copy, Debug, Default)]
#[repr(C)]
pub struct IpcReceived {
    /// Pass this to [`sys::IPC_REPLY`].
    pub token: usize,
    pub request_len: usize,
}

/// Options for [`sys::EVENT_WAIT`].
pub mod event_flags {
    /// Wait for all the bits in the mask, not just any of them.
    pub const ALL: u32 = 1;
    /// Clear the bits this wait matched, atomically with matching them.
    pub const CONSUME: u32 = 2;
}

/// What [`sys::EVENT_WAIT`] gets a pointer to. The bits seen come back through here and not as
/// the call's result, because on a 32-bit target a set with its top bits on would be read as an
/// error code.
#[derive(Clone, Copy, Debug, Default)]
#[repr(C)]
pub struct EventWait {
    pub mask: u32,
    /// From [`event_flags`].
    pub flags: u32,
    pub timeout_ms: usize,
    /// Filled in on success.
    pub seen: u32,
}

/// How serious a log message is. The numbers are what crosses the system call, and are part of
/// the binary log format too.
#[derive(Clone, Copy, PartialEq, Eq, Debug, PartialOrd, Ord)]
#[repr(u8)]
pub enum LogLevel {
    Error = 1,
    Warn = 2,
    Info = 3,
    Debug = 4,
}

impl LogLevel {
    pub const fn from_raw(raw: usize) -> Option<Self> {
        match raw {
            1 => Some(Self::Error),
            2 => Some(Self::Warn),
            3 => Some(Self::Info),
            4 => Some(Self::Debug),
            _ => None,
        }
    }
}

/// How long the name a log message gives for its module may be.
pub const LOG_MODULE_NAME_LEN: usize = 24;

/// A log message from user mode, as passed to [`sys::LOG_WRITE`], which returns 1 if the message
/// was taken, or 0 if a filter or the rate limit dropped it. Text past what the kernel keeps is
/// cut off.
#[derive(Clone, Copy, Debug)]
#[repr(C)]
pub struct LogWrite {
    /// A [`LogLevel`], as a number.
    pub level: usize,
    pub module: *const u8,
    pub module_len: usize,
    pub text: *const u8,
    pub text_len: usize,
}

/// What a module is, which decides how much it can do.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u32)]
pub enum ModuleKind {
    /// Runs in user mode, in its own memory domain. It may only make system calls.
    App = 1,
    /// As an app, but it's expected to stay up, serving requests from others.
    Service = 2,
    /// Runs in the kernel with full privileges, linked against the kernel's exports.
    Driver = 3,
}

impl ModuleKind {
    pub const fn from_raw(raw: u32) -> Option<Self> {
        match raw {
            1 => Some(Self::App),
            2 => Some(Self::Service),
            3 => Some(Self::Driver),
            _ => None,
        }
    }
}

/// Starts every module's manifest, so a loader can tell it from random data.
pub const MANIFEST_MAGIC: u32 = 0x4852_4d4e;
/// How long a module's name may be.
pub const MANIFEST_NAME_LEN: usize = 24;

/// What a module says about itself, in a section its linker script keeps.
#[derive(Clone, Copy, Debug)]
#[repr(C)]
pub struct Manifest {
    pub magic: u32,
    pub abi_version: u32,
    pub kind: u32,
    pub stack_size: u32,
    pub priority: u32,
    pub reserved: u32,
    pub name: [u8; MANIFEST_NAME_LEN],
}

impl Manifest {
    pub const SIZE: usize = 24 + MANIFEST_NAME_LEN;

    /// Builds a manifest. A name that's too long won't compile when this is in a static.
    pub const fn new(name: &str, kind: ModuleKind, stack_size: u32, priority: u32) -> Self {
        let bytes = name.as_bytes();
        assert!(bytes.len() <= MANIFEST_NAME_LEN, "module name too long");
        let mut out = [0; MANIFEST_NAME_LEN];
        let mut i = 0;
        while i < bytes.len() {
            out[i] = bytes[i];
            i += 1;
        }
        Self {
            magic: MANIFEST_MAGIC,
            abi_version: ABI_VERSION,
            kind: kind as u32,
            stack_size,
            priority,
            reserved: 0,
            name: out,
        }
    }

    /// The name up to its NUL padding, if it's valid text.
    pub fn name(&self) -> Option<&str> {
        let end = self.name.iter().position(|b| *b == 0).unwrap_or(MANIFEST_NAME_LEN);
        core::str::from_utf8(&self.name[..end]).ok()
    }
}

/// A driver's interrupt handler. Non-zero means the interrupt was its own.
pub type DriverIrqHandler = extern "C" fn(arg: usize) -> u32;

/// A driver's service, called on the caller's thread. Returns the reply's length, or a
/// negative [`Error`] code as given by [`Error::to_wire`].
pub type DriverServiceHandler =
    extern "C" fn(arg: usize, request: *const u8, request_len: usize, reply: *mut u8, reply_capacity: usize) -> usize;

/// How a loaded driver reaches the kernel. A module can't link against kernel symbols, so
/// this table is passed to its entry point. Versioned by [`ABI_VERSION`].
#[repr(C)]
pub struct DriverApi {
    pub print: extern "C" fn(text: *const u8, len: usize),
    /// Returns a handle for `irq_disconnect`, or a negative [`Error`] code.
    pub irq_connect_shared: extern "C" fn(line: u32, priority: u32, handler: DriverIrqHandler, arg: usize) -> i64,
    pub irq_disconnect: extern "C" fn(handle: i64),
    pub irq_raise_soft: extern "C" fn(),
    pub irq_soft_line: u32,
    pub alloc: extern "C" fn(size: usize, align: usize) -> *mut u8,
    pub free: extern "C" fn(memory: *mut u8),
    /// Returns a handle for `service_unregister`, or a negative [`Error`] code.
    pub service_register: extern "C" fn(name: *const u8, len: usize, handler: DriverServiceHandler, arg: usize) -> i64,
    pub service_unregister: extern "C" fn(handle: i64),
    pub panic: extern "C" fn(text: *const u8, len: usize) -> !,
    /// As [`sys::LOG_WRITE`], taking a [`LogLevel`] as a number. Does nothing without `CONFIG_LOG`.
    pub log: extern "C" fn(level: usize, module: *const u8, module_len: usize, text: *const u8, text_len: usize),
}

/// What a driver's entry point is being asked to do.
pub mod driver_op {
    pub const INIT: usize = 0;
    pub const EXIT: usize = 1;
}

/// What a module's panic leaves as its exit code.
pub const EXIT_PANIC: usize = 0xdead;
