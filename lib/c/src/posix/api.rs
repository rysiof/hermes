//! `POSIX_API`: what's left of `<unistd.h>` once the options above have theirs, about the one process
//! there is.

use crate::errno::{self, code};
use core::ffi::{c_char, c_int, c_long};

const _SC_ARG_MAX: c_int = 0;
const _SC_CLK_TCK: c_int = 2;
const _SC_OPEN_MAX: c_int = 4;
const _SC_PAGESIZE: c_int = 30;
const _SC_NPROCESSORS_CONF: c_int = 83;
const _SC_NPROCESSORS_ONLN: c_int = 84;
const _SC_THREAD_KEYS_MAX: c_int = 74;
const _SC_THREAD_STACK_MIN: c_int = 75;
const _SC_THREAD_THREADS_MAX: c_int = 76;
const _SC_SEM_NSEMS_MAX: c_int = 32;
const _SC_SEM_VALUE_MAX: c_int = 33;
const _SC_TIMER_MAX: c_int = 35;
const _SC_MQ_OPEN_MAX: c_int = 27;
const _SC_MQ_PRIO_MAX: c_int = 28;
const _SC_VERSION: c_int = 29;
const _SC_THREADS: c_int = 67;
const _SC_TIMERS: c_int = 11;
const _SC_SEMAPHORES: c_int = 21;
const _SC_MONOTONIC_CLOCK: c_int = 149;
const _SC_MESSAGE_PASSING: c_int = 20;
const VERSION: c_long = 200_809;

/// Whether an option's built in, as sysconf says it: its version, or -1.
fn option(on: bool) -> c_long {
    if on { VERSION } else { -1 }
}

#[unsafe(no_mangle)]
extern "C" fn sysconf(name: c_int) -> c_long {
    match name {
        _SC_ARG_MAX => 256,
        _SC_CLK_TCK => hermes_config::SYS_CLOCK_TICKS_PER_SEC as c_long,
        _SC_OPEN_MAX => hermes_config::POSIX_OPEN_MAX as c_long,
        _SC_PAGESIZE => 4096,
        _SC_NPROCESSORS_CONF => hermes_config::MP_MAX_NUM_CPUS as c_long,
        _SC_NPROCESSORS_ONLN => online_cpus(),
        _SC_THREAD_STACK_MIN => 1024,
        _SC_THREAD_THREADS_MAX => hermes_config::MAX_THREADS as c_long,
        _SC_TIMER_MAX => hermes_config::POSIX_TIMER_MAX as c_long,
        _SC_SEM_NSEMS_MAX => 256,
        _SC_SEM_VALUE_MAX => i32::MAX as c_long,
        _SC_MQ_PRIO_MAX => 32,
        _SC_VERSION => VERSION,
        _SC_THREADS => option(cfg!(CONFIG_POSIX_THREADS)),
        _SC_TIMERS => option(cfg!(CONFIG_POSIX_TIMERS)),
        _SC_SEMAPHORES => option(cfg!(CONFIG_POSIX_SEMAPHORES)),
        _SC_MONOTONIC_CLOCK => option(cfg!(CONFIG_POSIX_CLOCK)),
        _SC_MESSAGE_PASSING => option(cfg!(CONFIG_POSIX_MESSAGE_PASSING)),
        #[cfg(CONFIG_POSIX_THREADS)]
        _SC_THREAD_KEYS_MAX => hermes_config::POSIX_THREAD_KEYS_MAX as c_long,
        #[cfg(CONFIG_POSIX_MESSAGE_PASSING)]
        _SC_MQ_OPEN_MAX => hermes_config::POSIX_MQ_OPEN_MAX as c_long,
        _ => errno::fail(code::EINVAL),
    }
}

#[cfg(CONFIG_SMP)]
fn online_cpus() -> c_long {
    hermes::smp::online_cpus() as c_long
}

#[cfg(not(CONFIG_SMP))]
fn online_cpus() -> c_long {
    1
}

/// The one process, which is 1, as an init process would be.
#[unsafe(no_mangle)]
extern "C" fn getpid() -> c_int {
    1
}

#[unsafe(no_mangle)]
extern "C" fn getppid() -> c_int {
    0
}

#[unsafe(no_mangle)]
extern "C" fn getpagesize() -> c_int {
    4096
}

/// # Safety
/// `name` is `length` bytes C can write.
#[unsafe(no_mangle)]
unsafe extern "C" fn gethostname(name: *mut c_char, length: usize) -> c_int {
    const HOST: &[u8] = b"hermes\0";
    if name.is_null() || length < HOST.len() {
        return errno::fail(code::ENAMETOOLONG);
    }
    // SAFETY: as the caller says, and there's room, by the check above.
    unsafe { core::ptr::copy_nonoverlapping(HOST.as_ptr().cast(), name, HOST.len()) };
    0
}

/// What `uname` says of the node and the release: there's no hostname, and no version but the source's.
const NODENAME: &str = "hermes";
const RELEASE: &str = "0.70";

/// How long each of `struct utsname`'s fields is, its terminating null included.
const UTSNAME_FIELD: usize = 65;

/// C's `struct utsname`.
#[repr(C)]
pub struct Utsname {
    sysname: [c_char; UTSNAME_FIELD],
    nodename: [c_char; UTSNAME_FIELD],
    release: [c_char; UTSNAME_FIELD],
    version: [c_char; UTSNAME_FIELD],
    machine: [c_char; UTSNAME_FIELD],
}

fn fill(field: &mut [c_char; UTSNAME_FIELD], text: &str) {
    let bytes = &text.as_bytes()[..text.len().min(UTSNAME_FIELD - 1)];
    for (to, from) in field.iter_mut().zip(bytes) {
        *to = *from as c_char;
    }
    field[bytes.len()] = 0;
}

/// The machine, as the target says it, which is what a C program's build would have.
const MACHINE: &str = if cfg!(target_arch = "aarch64") {
    "aarch64"
} else if cfg!(target_arch = "arm") {
    "arm"
} else if cfg!(target_arch = "riscv64") {
    "riscv64"
} else if cfg!(target_arch = "riscv32") {
    "riscv32"
} else if cfg!(target_arch = "x86_64") {
    "x86_64"
} else if cfg!(target_arch = "x86") {
    "i586"
} else if cfg!(target_arch = "mips") {
    "mips"
} else if cfg!(target_arch = "sparc") {
    "sparc"
} else if cfg!(target_arch = "xtensa") {
    "xtensa"
} else {
    "unknown"
};

/// `uname`: Hermes, "hermes" as the node, as Zephyr's is "zephyr" with no hostname, a release and the CPU's
/// architecture.
///
/// # Safety
/// `out` is somewhere C can write a `struct utsname`.
#[unsafe(no_mangle)]
unsafe extern "C" fn uname(out: *mut Utsname) -> c_int {
    if out.is_null() {
        return errno::fail(code::EFAULT);
    }
    // SAFETY: as the caller says.
    let out = unsafe { &mut *out };
    fill(&mut out.sysname, "Hermes");
    fill(&mut out.nodename, NODENAME);
    fill(&mut out.release, RELEASE);
    fill(&mut out.version, RELEASE);
    fill(&mut out.machine, MACHINE);
    0
}
