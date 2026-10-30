//! The API of code running in user mode: threads in the image and loaded modules alike.
//!
//! Nothing here may touch kernel state, because in user mode it can't. It's system calls
//! all the way down, so it depends on nothing that needs to know the board or the kernel.
#![no_std]

use core::fmt;
pub use hermes_abi::{Error, IpcCall, IpcReceived, WAIT_FOREVER, sys};
use hermes_arch_api::syscall;

/// A kernel object the kernel has granted this thread's domain, by its number there.
pub type Handle = usize;

fn call(number: usize, a0: usize, a1: usize, a2: usize, a3: usize) -> Result<usize, Error> {
    // SAFETY: the kernel checks everything it's given.
    Error::from_wire(unsafe { syscall(number, a0, a1, a2, a3) })
}

/// Ends this thread, recording `code` where the kernel can report it.
pub fn exit(code: usize) -> ! {
    let _ = call(sys::EXIT, code, 0, 0, 0);
    // The kernel never returns from that. If it somehow did, the thread can't continue.
    loop {
        core::hint::spin_loop();
    }
}

/// Lets another thread of the same priority run.
pub fn yield_now() {
    let _ = call(sys::YIELD, 0, 0, 0, 0);
}

/// Blocks for at least `ms` milliseconds.
pub fn sleep(ms: usize) {
    let _ = call(sys::SLEEP_MS, ms, 0, 0, 0);
}

/// Writes to the console. Whole calls stay together.
pub fn write(text: &[u8]) -> Result<usize, Error> {
    call(sys::CONSOLE_WRITE, text.as_ptr() as usize, text.len(), 0, 0)
}

/// Kernel ticks since boot, wrapping on 32-bit targets.
pub fn uptime_ticks() -> usize {
    call(sys::UPTIME_TICKS, 0, 0, 0, 0).unwrap_or(0)
}

/// This thread's ID.
pub fn thread_id() -> usize {
    call(sys::THREAD_ID, 0, 0, 0, 0).unwrap_or(usize::MAX)
}

/// Takes a unit of a semaphore, waiting up to `timeout_ms`, or [`WAIT_FOREVER`].
pub fn sem_take(semaphore: Handle, timeout_ms: usize) -> Result<(), Error> {
    call(sys::SEM_TAKE, semaphore, timeout_ms, 0, 0).map(|_| ())
}

/// Returns a unit to a semaphore.
pub fn sem_give(semaphore: Handle) -> Result<(), Error> {
    call(sys::SEM_GIVE, semaphore, 0, 0, 0).map(|_| ())
}

/// Offers a service under `name`. Returns the handle to receive requests on.
pub fn service_register(name: &str) -> Result<Handle, Error> {
    call(sys::SERVICE_REGISTER, name.as_ptr() as usize, name.len(), 0, 0)
}

/// Finds a service by name. Returns a handle to call it through.
pub fn service_lookup(name: &str) -> Result<Handle, Error> {
    call(sys::SERVICE_LOOKUP, name.as_ptr() as usize, name.len(), 0, 0)
}

/// Sends a request to a service and waits for its reply. Returns the reply's length.
pub fn ipc_call(service: Handle, request: &[u8], reply: &mut [u8]) -> Result<usize, Error> {
    let message = IpcCall {
        request: request.as_ptr(),
        request_len: request.len(),
        reply: reply.as_mut_ptr(),
        reply_capacity: reply.len(),
    };
    call(sys::IPC_CALL, service, &raw const message as usize, 0, 0)
}

/// Waits for the next request, copying it to `buffer`.
pub fn ipc_receive(service: Handle, buffer: &mut [u8]) -> Result<IpcReceived, Error> {
    let mut received = IpcReceived::default();
    call(
        sys::IPC_RECEIVE,
        service,
        buffer.as_mut_ptr() as usize,
        buffer.len(),
        &raw mut received as usize,
    )?;
    Ok(received)
}

/// Answers the request identified by `token`, which unblocks its caller.
pub fn ipc_reply(token: usize, reply: &[u8]) -> Result<(), Error> {
    call(sys::IPC_REPLY, token, reply.as_ptr() as usize, reply.len(), 0).map(|_| ())
}

/// Lets `core::write!` format to the console from user mode.
pub struct Console;

impl fmt::Write for Console {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        write(text.as_bytes()).map(|_| ()).map_err(|_| fmt::Error)
    }
}

/// Formats to the console from user mode.
#[macro_export]
macro_rules! uprintln {
    ($($arg:tt)*) => {{
        use core::fmt::Write as _;
        let _ = core::writeln!($crate::Console, $($arg)*);
    }};
}
