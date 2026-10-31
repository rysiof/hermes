//! The API of code running in user mode: threads in the image and loaded modules alike.
//!
//! Nothing here may touch kernel state, because in user mode it can't. It's system calls
//! all the way down, so it depends on nothing that needs to know the board or the kernel.
#![no_std]

use core::cell::UnsafeCell;
use core::fmt;
use core::marker::PhantomData;
use core::ops::{Deref, DerefMut};
use core::sync::atomic::{AtomicU32, Ordering};
pub use hermes_abi::{
    EXIT_PANIC, Error, EventWait, IpcCall, IpcReceived, LogLevel, LogWrite, Manifest, ModuleKind, WAIT_FOREVER,
    event_flags, sys,
};
#[cfg(not(target_has_atomic = "ptr"))]
use hermes_arch_api::atomic::*;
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

/// Blocks while `word` holds `expected`, for up to `timeout_ms` or [`WAIT_FOREVER`], until someone
/// wakes it. [`Error::Again`] if it didn't hold that when the kernel looked, and
/// [`Error::TimedOut`] if the timeout ran out. It can end with no change to the word, so
/// callers look again.
pub fn futex_wait(word: &AtomicU32, expected: u32, timeout_ms: usize) -> Result<(), Error> {
    call(
        sys::FUTEX_WAIT,
        word.as_ptr() as usize,
        expected as usize,
        timeout_ms,
        0,
    )
    .map(|_| ())
}

/// Wakes up to `count` threads waiting on `word`, most urgent first, and says how many that was.
/// Pass `usize::MAX` for all of them.
pub fn futex_wake(word: &AtomicU32, count: usize) -> Result<usize, Error> {
    call(sys::FUTEX_WAKE, word.as_ptr() as usize, count, 0, 0)
}

/// Sets bits in an event set, waking whoever that satisfies.
pub fn event_post(event: Handle, bits: u32) -> Result<(), Error> {
    call(sys::EVENT_POST, event, bits as usize, 0, 0).map(|_| ())
}

/// Clears bits in an event set.
pub fn event_clear(event: Handle, bits: u32) -> Result<(), Error> {
    call(sys::EVENT_CLEAR, event, bits as usize, 0, 0).map(|_| ())
}

/// Waits for bits in an event set, as `flags` from [`event_flags`] say, and returns those seen.
pub fn event_wait(event: Handle, mask: u32, flags: u32, timeout_ms: usize) -> Result<u32, Error> {
    let mut request = EventWait {
        mask,
        flags,
        timeout_ms,
        seen: 0,
    };
    call(sys::EVENT_WAIT, event, &raw mut request as usize, 0, 0)?;
    Ok(request.seen)
}

/// Adds a message to a queue, waiting up to `timeout_ms` for room. A message has to be of exactly
/// the queue's size, or this is [`Error::Invalid`].
pub fn msgq_put(queue: Handle, message: &[u8], timeout_ms: usize) -> Result<(), Error> {
    call(
        sys::MSGQ_PUT,
        queue,
        message.as_ptr() as usize,
        message.len(),
        timeout_ms,
    )
    .map(|_| ())
}

/// Takes the oldest message from a queue, waiting up to `timeout_ms` for one.
pub fn msgq_get(queue: Handle, buffer: &mut [u8], timeout_ms: usize) -> Result<(), Error> {
    call(
        sys::MSGQ_GET,
        queue,
        buffer.as_mut_ptr() as usize,
        buffer.len(),
        timeout_ms,
    )
    .map(|_| ())
}

/// Publishes a message of exactly the channel's size to a zbus channel. The timeout covers getting
/// the channel and any wait for room in its observers' queues. [`Error::Invalid`] means its validator
/// refused it, and [`Error::NoResources`] that it went out, and some observer missed it.
pub fn zbus_publish(channel: Handle, message: &[u8], timeout_ms: usize) -> Result<(), Error> {
    call(
        sys::ZBUS_PUBLISH,
        channel,
        message.as_ptr() as usize,
        message.len(),
        timeout_ms,
    )
    .map(|_| ())
}

/// Reads the message of a zbus channel, which has to fit `buffer` exactly.
pub fn zbus_read(channel: Handle, buffer: &mut [u8], timeout_ms: usize) -> Result<(), Error> {
    call(
        sys::ZBUS_READ,
        channel,
        buffer.as_mut_ptr() as usize,
        buffer.len(),
        timeout_ms,
    )
    .map(|_| ())
}

/// No one holds it.
const UNLOCKED: u32 = 0;
/// Someone holds it, and nobody is known to be waiting, so unlocking need not call the kernel.
const LOCKED: u32 = 1;
/// Someone holds it and others may be waiting, so unlocking has to wake one.
const CONTENDED: u32 = 2;

/// A mutex for the threads of a domain, around some data. It's a word in the domain's own memory,
/// so while it's free, taking and releasing it need no system call, and only those that have to
/// wait involve the kernel, through a futex.
///
/// Keep it somewhere its threads can all write: `static M: UserData<Mutex<T>>`, in the image.
///
/// The kernel doesn't know who holds it, so there's no priority inheritance, and if the holder
/// dies it stays locked: waiters should use [`Mutex::lock_timeout`] if that can happen, and threads
/// of a domain trust each other anyway. A waiter dying harms nothing. It isn't recursive, and
/// locking it twice on a thread deadlocks with itself.
pub struct Mutex<T> {
    word: AtomicU32,
    value: UnsafeCell<T>,
}

// SAFETY: the word lets one thread at a time at the value, which can move between threads.
unsafe impl<T: Send> Sync for Mutex<T> {}

impl<T> Mutex<T> {
    pub const fn new(value: T) -> Self {
        Self {
            word: AtomicU32::new(UNLOCKED),
            value: UnsafeCell::new(value),
        }
    }

    /// Takes it if it's free, without any system call.
    pub fn try_lock(&self) -> Option<MutexGuard<'_, T>> {
        self.word
            .compare_exchange(UNLOCKED, LOCKED, Ordering::Acquire, Ordering::Relaxed)
            .ok()
            .map(|_| self.guard())
    }

    /// Takes it, for as long as that takes.
    pub fn lock(&self) -> MutexGuard<'_, T> {
        self.lock_timeout(WAIT_FOREVER).expect("waiting forever can't time out")
    }

    /// Takes it, or gives up after `timeout_ms`. A wait is timed afresh after each time this thread
    /// is woken and finds someone else got there first, so it can take longer than that overall.
    pub fn lock_timeout(&self, timeout_ms: usize) -> Result<MutexGuard<'_, T>, Error> {
        if let Some(guard) = self.try_lock() {
            return Ok(guard);
        }
        // Whoever gets it from here can't know that nobody else is waiting, so says there may be.
        // That costs at most one needless wake.
        while self.word.swap(CONTENDED, Ordering::Acquire) != UNLOCKED {
            match futex_wait(&self.word, CONTENDED, timeout_ms) {
                // Woken, or it changed in the gap before the kernel looked.
                Ok(()) | Err(Error::Again) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(self.guard())
    }

    fn guard(&self) -> MutexGuard<'_, T> {
        MutexGuard {
            mutex: self,
            not_send: PhantomData,
        }
    }
}

/// Access to a [`Mutex`]'s value, until this goes.
pub struct MutexGuard<'a, T> {
    mutex: &'a Mutex<T>,
    not_send: PhantomData<*mut ()>,
}

impl<T> Deref for MutexGuard<'_, T> {
    type Target = T;

    fn deref(&self) -> &T {
        // SAFETY: holding the mutex, shown by this guard's existence.
        unsafe { &*self.mutex.value.get() }
    }
}

impl<T> DerefMut for MutexGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: holding the mutex, and this guard is borrowed exclusively.
        unsafe { &mut *self.mutex.value.get() }
    }
}

impl<T> Drop for MutexGuard<'_, T> {
    fn drop(&mut self) {
        if self.mutex.word.swap(UNLOCKED, Ordering::Release) == CONTENDED {
            // This can only fail if the mutex isn't in writable memory, in which case it could
            // never have been locked, and there's nobody to tell in a destructor.
            let _ = futex_wake(&self.mutex.word, 1);
        }
    }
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
