//! The API of code running in user mode: threads in the image and loaded modules alike.
//!
//! Nothing here may touch kernel state, because in user mode it can't. It's system calls
//! all the way down, so it depends on nothing that needs to know the board or the kernel.
#![no_std]

use core::fmt;
pub use hermes_abi::{
    EXIT_PANIC, Error, IpcCall, IpcReceived, LogLevel, LogWrite, Manifest, ModuleKind, WAIT_FOREVER, sys,
};
use hermes_arch_api::syscall;
pub use hermes_kcore::telemetry;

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

/// Writes to the console. Up to 256 bytes stay together.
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

/// Logs text under a module's name. Returns false if a filter or this domain's rate limit dropped
/// it, and an error if the arguments were bad, or the kernel was built without logging.
pub fn log(level: LogLevel, module: &str, text: &[u8]) -> Result<bool, Error> {
    let message = LogWrite {
        level: level as usize,
        module: module.as_ptr(),
        module_len: module.len(),
        text: text.as_ptr(),
        text_len: text.len(),
    };
    call(sys::LOG_WRITE, &raw const message as usize, 0, 0, 0).map(|taken| taken != 0)
}

/// Formats a message and logs it. It takes a stack of the module's, and is cut off at 128 bytes.
#[doc(hidden)]
pub fn log_args(level: LogLevel, module: &str, args: fmt::Arguments<'_>) -> Result<bool, Error> {
    use core::fmt::Write as _;
    let mut text = hermes_kcore::log::text::FixedText::<128>::new();
    let _ = text.write_fmt(args);
    log(level, module, text.as_bytes())
}

/// Logs an error from user mode: `ulog_error!("my_app", "reading {}", x)`.
#[macro_export]
macro_rules! ulog_error {
    ($module:expr, $($arg:tt)*) => { $crate::log_args($crate::LogLevel::Error, $module, core::format_args!($($arg)*)) };
}

/// Logs a warning from user mode. See [`ulog_error!`].
#[macro_export]
macro_rules! ulog_warn {
    ($module:expr, $($arg:tt)*) => { $crate::log_args($crate::LogLevel::Warn, $module, core::format_args!($($arg)*)) };
}

/// Logs a message from user mode. See [`ulog_error!`].
#[macro_export]
macro_rules! ulog_info {
    ($module:expr, $($arg:tt)*) => { $crate::log_args($crate::LogLevel::Info, $module, core::format_args!($($arg)*)) };
}

/// Logs a debugging message from user mode. See [`ulog_error!`].
#[macro_export]
macro_rules! ulog_debug {
    ($module:expr, $($arg:tt)*) => { $crate::log_args($crate::LogLevel::Debug, $module, core::format_args!($($arg)*)) };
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

#[doc(hidden)]
pub use hermes_arch_api::set_sim_syscall;

/// Declares a loadable program that runs in user mode: its manifest and entry point. An app
/// is expected to finish, and a service to stay up answering requests; the kernel treats them
/// the same way, but tools can tell them apart.
///
/// ```ignore
/// #![no_std]
/// #![no_main]
/// fn main() { hermes_user::uprintln!("hello"); }
/// hermes_user::app!(name = "hello", stack = 8192, priority = 12, main);
/// ```
#[macro_export]
macro_rules! app {
    (name = $name:literal, stack = $stack:expr, priority = $priority:expr, $main:path) => {
        $crate::__module!($crate::ModuleKind::App, $name, $stack, $priority, $main);
    };
}

/// Declares a loadable service. See [`app!`].
#[macro_export]
macro_rules! service {
    (name = $name:literal, stack = $stack:expr, priority = $priority:expr, $main:path) => {
        $crate::__module!($crate::ModuleKind::Service, $name, $stack, $priority, $main);
    };
}

#[doc(hidden)]
#[macro_export]
macro_rules! __module {
    ($kind:expr, $name:literal, $stack:expr, $priority:expr, $main:path) => {
        #[used]
        static MANIFEST: $crate::Manifest = $crate::Manifest::new($name, $kind, $stack, $priority);

        /// Where the kernel enters. On the simulator, the second argument says where system
        /// calls go; everywhere else it means nothing.
        #[unsafe(no_mangle)]
        extern "C" fn _start(arg: usize, sim_syscall: usize) -> ! {
            $crate::set_sim_syscall(sim_syscall);
            // The manifest is only ever read from the image by the kernel, so this is what
            // keeps the linker from dropping it.
            let _ = unsafe { core::ptr::read_volatile(&raw const MANIFEST.magic) };
            let _ = arg;
            $main();
            $crate::exit(0)
        }

        #[panic_handler]
        fn panic(info: &core::panic::PanicInfo) -> ! {
            $crate::uprintln!("panic in {}: {}", $name, info);
            $crate::exit($crate::EXIT_PANIC)
        }

        $crate::__host_support!();
    };
}

/// Gives a module a heap of `$size` bytes inside its own memory, so that `alloc`'s types work.
/// A module has one thread, so nothing here needs a lock.
#[macro_export]
macro_rules! heap {
    ($size:expr) => {
        const _: () = {
            use core::alloc::{GlobalAlloc, Layout};
            use core::cell::UnsafeCell;
            use $crate::heap_support::{Heap, Words};

            #[repr(align(16))]
            struct Storage(UnsafeCell<[u64; $size / 8]>);
            // SAFETY: a module has one thread.
            unsafe impl Sync for Storage {}
            static STORAGE: Storage = Storage(UnsafeCell::new([0; $size / 8]));

            struct State(UnsafeCell<(Heap, bool)>);
            // SAFETY: a module has one thread.
            unsafe impl Sync for State {}
            static STATE: State = State(UnsafeCell::new((Heap::empty(), false)));

            struct Memory;
            impl Words for Memory {
                fn len(&self) -> usize {
                    $size / 8
                }
                fn get(&self, word: usize) -> u64 {
                    assert!(word < $size / 8);
                    // SAFETY: in bounds, and metadata words aren't inside any allocation.
                    unsafe { STORAGE.0.get().cast::<u64>().add(word).read() }
                }
                fn set(&mut self, word: usize, value: u64) {
                    assert!(word < $size / 8);
                    // SAFETY: as in `get`.
                    unsafe { STORAGE.0.get().cast::<u64>().add(word).write(value) }
                }
            }

            struct Allocator;
            // SAFETY: memory comes from the heap above, which hands each range out only once.
            unsafe impl GlobalAlloc for Allocator {
                unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
                    // SAFETY: a module has one thread, so this is the only reference.
                    let state = unsafe { &mut *STATE.0.get() };
                    let base = STORAGE.0.get() as usize;
                    if !state.1 {
                        state.0.init(&mut Memory, base);
                        state.1 = true;
                    }
                    match state.0.alloc(&mut Memory, layout.size(), layout.align()) {
                        Ok(offset) => (base + offset) as *mut u8,
                        Err(_) => core::ptr::null_mut(),
                    }
                }

                unsafe fn dealloc(&self, memory: *mut u8, _layout: Layout) {
                    // SAFETY: as in `alloc`.
                    let state = unsafe { &mut *STATE.0.get() };
                    let offset = memory as usize - STORAGE.0.get() as usize;
                    state
                        .0
                        .free(&mut Memory, offset)
                        .expect("freed memory that isn't allocated");
                }
            }

            #[global_allocator]
            static ALLOCATOR: Allocator = Allocator;
        };
    };
}

#[doc(hidden)]
pub mod heap_support {
    pub use hermes_kcore::heap::{Heap, Words};
}

/// What a module needs on a host target from the C library it doesn't have, and from the
/// unwinder that's never used. Elsewhere precompiled `compiler_builtins` provides the first lot.
/// This expands in the module, not here, so as not to replace the C library in the simulator's
/// own image. Volatile, or the compiler would turn these loops into calls to themselves.
#[doc(hidden)]
#[macro_export]
macro_rules! __host_support {
    () => {
        #[cfg(target_os = "linux")]
        mod __host_support {
            use core::ffi::c_void;

            #[unsafe(no_mangle)]
            extern "C" fn rust_eh_personality() {}

            #[unsafe(no_mangle)]
            extern "C" fn _Unwind_Resume() -> ! {
                loop {
                    core::hint::spin_loop();
                }
            }

            #[unsafe(no_mangle)]
            unsafe extern "C" fn memcpy(to: *mut c_void, from: *const c_void, len: usize) -> *mut c_void {
                // SAFETY: as the C standard requires of the caller.
                unsafe { memmove(to, from, len) }
            }

            #[unsafe(no_mangle)]
            unsafe extern "C" fn memmove(to: *mut c_void, from: *const c_void, len: usize) -> *mut c_void {
                let (dest, source) = (to.cast::<u8>(), from.cast::<u8>());
                let forward = (to as usize) < (from as usize);
                for i in 0..len {
                    let i = if forward { i } else { len - 1 - i };
                    // SAFETY: as the C standard requires of the caller.
                    unsafe { dest.add(i).write_volatile(source.add(i).read_volatile()) };
                }
                to
            }

            #[unsafe(no_mangle)]
            unsafe extern "C" fn memset(to: *mut c_void, value: i32, len: usize) -> *mut c_void {
                for i in 0..len {
                    // SAFETY: as the C standard requires of the caller.
                    unsafe { to.cast::<u8>().add(i).write_volatile(value as u8) };
                }
                to
            }

            #[unsafe(no_mangle)]
            unsafe extern "C" fn memcmp(a: *const c_void, b: *const c_void, len: usize) -> i32 {
                for i in 0..len {
                    // SAFETY: as the C standard requires of the caller.
                    let (x, y) = unsafe {
                        (
                            a.cast::<u8>().add(i).read_volatile(),
                            b.cast::<u8>().add(i).read_volatile(),
                        )
                    };
                    if x != y {
                        return i32::from(x) - i32::from(y);
                    }
                }
                0
            }

            #[unsafe(no_mangle)]
            unsafe extern "C" fn bcmp(a: *const c_void, b: *const c_void, len: usize) -> i32 {
                // SAFETY: as the C standard requires of the caller.
                unsafe { memcmp(a, b, len) }
            }
        }
    };
}
