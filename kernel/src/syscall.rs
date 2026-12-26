//! System calls: the kernel's only door from user mode. Everything passed in is treated as
//! hostile, and checked against the calling thread's domain before use.

use crate::domain::{self, DomainId, Object};
use crate::lock::KernelGuard;
use crate::time::{self, Timeout};
use crate::{Cpu, thread};
use core::sync::atomic::{AtomicU32, Ordering};
use hermes_abi::{Error, EventWait, IpcCall, IpcReceived, WAIT_FOREVER, sys};
use hermes_arch_api::Arch;
#[cfg(not(target_has_atomic = "ptr"))]
use hermes_arch_api::atomic::*;
use hermes_kcore::sync::event::Wanted;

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

/// Keeps a buffer of the caller's from faulting, while this is alive: what the kernel can't do in
/// the moment it has to reach it with interrupts masked. Nothing for what's not paged.
#[cfg(CONFIG_DEMAND_PAGING)]
pub(crate) fn pin_buffer(addr: usize, len: usize, write: bool) -> Result<crate::mm::paging::UserPin, Error> {
    crate::mm::paging::UserPin::new(addr, len, write)
}

/// There's nothing that could fault, so nothing to do.
#[cfg(not(CONFIG_DEMAND_PAGING))]
#[inline(always)]
pub(crate) fn pin_buffer(_addr: usize, _len: usize, _write: bool) -> Result<NoPin, Error> {
    Ok(NoPin)
}

/// What there is to hold on to when nothing has to be held on to.
#[cfg(not(CONFIG_DEMAND_PAGING))]
pub(crate) struct NoPin;

#[cfg(not(CONFIG_DEMAND_PAGING))]
impl NoPin {
    #[inline(always)]
    pub(crate) fn on_this_cpu(&self, _guard: &KernelGuard) {}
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
        let mut offsets = chunk..len.min(chunk + CONSOLE_CHUNK);
        // Before this checks that it's still allowed, and writing it takes interrupts masked.
        let _pin = pin_buffer(addr + chunk, offsets.len(), false)?;
        crate::console::write_raw(|| {
            // SAFETY: just checked as readable by the caller, so it's mapped.
            offsets
                .next()
                .map(|offset| unsafe { ((addr + offset) as *const u8).read_volatile() })
        });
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

fn event_bits(bits: usize) -> Result<u32, Error> {
    u32::try_from(bits).map_err(|_| Error::Invalid)
}

fn event(handle: usize) -> Result<&'static crate::sync::Event, Error> {
    let mut guard = KernelGuard::lock();
    let domain = current_domain(&mut guard);
    match domain::object(&mut guard.token, domain, handle) {
        Some(Object::Event(event)) => Ok(event),
        _ => Err(Error::BadHandle),
    }
}

/// The two ends of the system call: a bit set would be misread as an error if it were the result.
fn event_wait(handle: usize, addr: usize) -> Result<usize, Error> {
    let event = event(handle)?;
    let mut request: EventWait = read_struct(addr)?;
    // Also now, so that a place that can't be written is found out before any events are consumed.
    write_struct(addr, request)?;
    let wanted = Wanted::from_flags(request.mask, request.flags).ok_or(Error::Invalid)?;
    if request.mask == 0 {
        return Err(Error::Invalid);
    }
    request.seen = event
        .wait_from_user(wanted, timeout_from(request.timeout_ms))
        .map_err(|_| Error::TimedOut)?;
    write_struct(addr, request)?;
    Ok(0)
}

/// A domain's message queue, once the buffer has been shown to be the size of a message.
fn message_queue(handle: usize, len: usize) -> Result<&'static dyn crate::sync::UserQueue, Error> {
    let mut guard = KernelGuard::lock();
    let domain = current_domain(&mut guard);
    match domain::object(&mut guard.token, domain, handle) {
        Some(Object::MsgQueue(queue)) if queue.message_size() == len => Ok(queue),
        Some(Object::MsgQueue(_)) => Err(Error::Invalid),
        _ => Err(Error::BadHandle),
    }
}

/// A domain's zbus channel, once the buffer has been shown to be the size of a message.
#[cfg(CONFIG_ZBUS)]
fn zbus_channel(handle: usize, len: usize) -> Result<&'static dyn crate::zbus::UserChannel, Error> {
    let mut guard = KernelGuard::lock();
    let domain = current_domain(&mut guard);
    match domain::object(&mut guard.token, domain, handle) {
        Some(Object::ZbusChannel(channel)) if channel.message_size() == len => Ok(channel),
        Some(Object::ZbusChannel(_)) => Err(Error::Invalid),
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
        sys::FUTEX_WAIT => crate::sync::futex_wait_from_user(a0, a1, timeout_from(a2)),
        sys::FUTEX_WAKE => crate::sync::futex_wake_from_user(a0, a1),
        sys::EVENT_POST => {
            event(a0)?.post(event_bits(a1)?);
            Ok(0)
        }
        sys::EVENT_CLEAR => {
            event(a0)?.clear(event_bits(a1)?);
            Ok(0)
        }
        sys::EVENT_WAIT => event_wait(a0, a1),
        sys::MSGQ_PUT => message_queue(a0, a2)?.put_from_user(a1, timeout_from(a3)).map(|()| 0),
        sys::MSGQ_GET => message_queue(a0, a2)?.get_to_user(a1, timeout_from(a3)).map(|()| 0),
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
        #[cfg(CONFIG_ZBUS)]
        sys::ZBUS_PUBLISH => zbus_channel(a0, a2)?
            .publish_from_user(a1, timeout_from(a3))
            .map(|()| 0),
        #[cfg(CONFIG_ZBUS)]
        sys::ZBUS_READ => zbus_channel(a0, a2)?.read_to_user(a1, timeout_from(a3)).map(|()| 0),
        _ => Err(Error::NoSuchCall),
    }
}

static COUNT: AtomicU32 = AtomicU32::new(0);

/// How many system calls there have been, which shows up a fast path that isn't.
pub fn count() -> u32 {
    COUNT.load(Ordering::Relaxed)
}

/// Where a port's trap path sends a system call.
#[unsafe(no_mangle)]
extern "C" fn hermes_syscall(number: usize, a0: usize, a1: usize, a2: usize, a3: usize) -> usize {
    COUNT.fetch_add(1, Ordering::Relaxed);
    #[cfg(CONFIG_IRQ_TEST_HOOK)]
    crate::irq::run_syscall_test_hook();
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
    #[cfg(CONFIG_IRQ_TEST_HOOK)]
    crate::irq::run_fault_test_hook();
    crate::println!(
        "user fault: thread {} ended, cause {:#x} at {:#x}",
        thread::current().index(),
        cause,
        address
    );
    // Not in one hold of the lock, and something can come between the two: another CPU, or on Cortex-M, where this is
    // an exception and the switch another, less urgent than any interrupt, an interrupt. Either finds it ended and not
    // gone, and starts nothing on its stack nor gives it away: `Kernel::still_leaving`. With several CPUs the switch has
    // to be in a hold of the lock, which this doesn't have. The first lock taken after the end has it: that's
    // `hermes_pick_switch`'s own, in `leave_if_ended`, which switches with it held.
    thread::end_current(thread::ThreadEnd::Faulted { cause, address });
    Cpu::reschedule();
}
