//! System calls: the kernel's only door from user mode. Everything passed in is treated as
//! hostile, and checked against the calling thread's domain before use.

use crate::domain::{self, DomainId, Object};
use crate::lock::KernelGuard;
use crate::time::{self, Timeout};
use crate::{Cpu, thread};
use hermes_abi::{Error, IpcCall, IpcReceived, WAIT_FOREVER, sys};
use hermes_arch_api::Arch;
use hermes_drivers::serial::{CONSOLE, Uart};

fn current_domain(guard: &mut KernelGuard) -> DomainId {
    thread::current_domain(guard).expect("a system call from a thread with no domain")
}

/// Checks that the caller may access a buffer, and returns the address to use.
pub(crate) fn check_buffer(addr: usize, len: usize, write: bool) -> Result<usize, Error> {
    let mut guard = KernelGuard::lock();
    let domain = current_domain(&mut guard);
    if domain::allows(&mut guard.token, domain, addr, len, write) {
        Ok(addr)
    } else {
        Err(Error::BadAddress)
    }
}

/// Reads a structure the caller passed by pointer. Works on a copy, so that another thread
/// of the domain can't change it between the checks and the use.
fn read_struct<T: Copy>(addr: usize) -> Result<T, Error> {
    if !addr.is_multiple_of(align_of::<T>()) {
        return Err(Error::BadAddress);
    }
    check_buffer(addr, size_of::<T>(), false)?;
    // SAFETY: the domain may access this memory, so it's mapped, it's aligned as just
    // checked, and the callers' types are valid for any bit pattern.
    Ok(unsafe { (addr as *const T).read_volatile() })
}

fn write_struct<T: Copy>(addr: usize, value: T) -> Result<(), Error> {
    if !addr.is_multiple_of(align_of::<T>()) {
        return Err(Error::BadAddress);
    }
    check_buffer(addr, size_of::<T>(), true)?;
    // SAFETY: as in `read_struct`, for writing.
    unsafe { (addr as *mut T).write_volatile(value) };
    Ok(())
}

fn timeout_from(ms: usize) -> Timeout {
    match ms {
        WAIT_FOREVER => Timeout::Forever,
        0 => Timeout::NoWait,
        ms => Timeout::from_millis(ms as u64),
    }
}

/// Longest stretch of a console write with interrupts masked. A slow console and a long
/// buffer mustn't let user mode hold off the whole system.
const CONSOLE_CHUNK: usize = 256;

fn console_write(addr: usize, len: usize) -> Result<usize, Error> {
    check_buffer(addr, len, false)?;
    for chunk in (0..len).step_by(CONSOLE_CHUNK) {
        let _guard = KernelGuard::lock();
        for offset in chunk..len.min(chunk + CONSOLE_CHUNK) {
            // SAFETY: just checked as readable by the caller, so it's mapped.
            CONSOLE.putc(unsafe { ((addr + offset) as *const u8).read_volatile() });
        }
    }
    Ok(len)
}

fn semaphore(handle: usize) -> Result<&'static crate::sync::Semaphore, Error> {
    let mut guard = KernelGuard::lock();
    let domain = current_domain(&mut guard);
    match domain::object(&mut guard.token, domain, handle) {
        Some(Object::Semaphore(semaphore)) => Ok(semaphore),
        _ => Err(Error::BadHandle),
    }
}

fn dispatch(number: usize, a0: usize, a1: usize, a2: usize, a3: usize) -> Result<usize, Error> {
    match number {
        sys::EXIT => thread::exit_with_code(a0),
        sys::YIELD => {
            thread::yield_now();
            Ok(0)
        }
        sys::SLEEP_MS => {
            thread::sleep(a0 as u64);
            Ok(0)
        }
        sys::CONSOLE_WRITE => console_write(a0, a1),
        sys::UPTIME_TICKS => Ok(time::now() as usize),
        sys::THREAD_ID => Ok(thread::current().index()),
        sys::SEM_TAKE => semaphore(a0)?
            .take(timeout_from(a1))
            .map(|()| 0)
            .map_err(|_| Error::TimedOut),
        sys::SEM_GIVE => {
            semaphore(a0)?.give();
            Ok(0)
        }
        sys::SERVICE_REGISTER => crate::ipc::register_from_user(a0, a1),
        sys::SERVICE_LOOKUP => crate::ipc::lookup_from_user(a0, a1),
        sys::IPC_CALL => {
            let message: IpcCall = read_struct(a1)?;
            crate::ipc::call_from_user(a0, message)
        }
        sys::IPC_RECEIVE => {
            write_struct(a3, IpcReceived::default())?;
            let received = crate::ipc::receive_from_user(a0, a1, a2)?;
            write_struct(a3, received)?;
            Ok(0)
        }
        sys::IPC_REPLY => crate::ipc::reply_from_user(a0, a1, a2).map(|()| 0),
        #[cfg(CONFIG_LOG)]
        sys::LOG_WRITE => crate::log::user::write_from_user(read_struct(a0)?),
        _ => Err(Error::NoSuchCall),
    }
}

/// Where a port's trap path sends a system call.
#[unsafe(no_mangle)]
extern "C" fn hermes_syscall(number: usize, a0: usize, a1: usize, a2: usize, a3: usize) -> usize {
    // The result is known not to be mistaken for an error by being small on all targets:
    // addresses and handles are nowhere near the top of the address space.
    match dispatch(number, a0, a1, a2, a3) {
        Ok(value) => value,
        Err(error) => error.to_wire(),
    }
}

/// A thread in user mode did something it may not. It ends here, and nothing else notices.
#[unsafe(no_mangle)]
extern "C" fn hermes_user_fault(cause: usize, address: usize) {
    crate::println!(
        "user fault: thread {} ended, cause {:#x} at {:#x}",
        thread::current().index(),
        cause,
        address
    );
    thread::end_current(thread::ThreadEnd::Faulted { cause, address });
    Cpu::reschedule();
}
