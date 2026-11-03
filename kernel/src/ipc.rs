//! Named services, and the messages their clients send them.
//!
//! A call is a rendezvous: the caller blocks until the service has replied, and the kernel
//! copies the messages, so neither ever sees the other's memory. The caller's buffers stay
//! valid throughout, because it's blocked, and its domain can't go away while it's in use.
//!
//! A service is usually a user-mode thread looping on receive and reply. It can also be a
//! function from a loaded driver, which runs on the caller's thread, in the kernel.

use crate::domain::{self, DomainId, Object};
use crate::lock::{KCell, KernelGuard};
use crate::thread::{self, WaitList, kernel, reschedule_unless_isr};
use crate::time::Timeout;
use hermes_abi::{DriverServiceHandler, Error, IpcCall, IpcReceived, MANIFEST_NAME_LEN};
use hermes_kcore::ThreadId;

const MAX_SERVICES: usize = hermes_config::MAX_SERVICES as usize;
const MAX_MESSAGE: usize = hermes_config::IPC_MAX_MESSAGE as usize;
const THREADS: usize = hermes_config::MAX_THREADS as usize;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Backend {
    /// Threads of this domain answer it.
    Domain(DomainId),
    /// A driver's function does.
    #[cfg_attr(not(CONFIG_LOADER), allow(dead_code))]
    Function(DriverFunction),
}

#[derive(Clone, Copy)]
struct DriverFunction {
    handler: DriverServiceHandler,
    arg: usize,
}

impl PartialEq for DriverFunction {
    fn eq(&self, other: &Self) -> bool {
        core::ptr::fn_addr_eq(self.handler, other.handler) && self.arg == other.arg
    }
}

impl Eq for DriverFunction {}

#[derive(Clone, Copy)]
struct Service {
    name: [u8; MANIFEST_NAME_LEN],
    name_len: usize,
    backend: Backend,
}

/// The waiting side of each service, apart because it needs a fixed address.
struct Queues {
    callers: KCell<WaitList>,
    servers: KCell<WaitList>,
}

static QUEUES: [Queues; MAX_SERVICES] = [const {
    Queues {
        callers: KCell::new(WaitList::new()),
        servers: KCell::new(WaitList::new()),
    }
}; MAX_SERVICES];

/// A caller's side of a call in progress: blocked until `result` is filled in.
#[derive(Clone, Copy)]
struct Call {
    message: IpcCall,
    #[cfg_attr(not(CONFIG_LOADER), allow(dead_code))]
    service: u16,
    /// Who's working on it, once someone is.
    server: Option<ThreadId>,
    /// Tells this call from an earlier one by the same thread.
    sequence: u16,
    result: Option<Result<usize, Error>>,
}

struct State {
    services: [Option<Service>; MAX_SERVICES],
    calls: [Option<Call>; THREADS],
    sequence: u16,
}

// SAFETY: the raw pointers in `IpcCall` are checked addresses, not references, and this is
// only reached under the kernel lock.
unsafe impl Send for State {}

static STATE: KCell<State> = KCell::new(State {
    services: [None; MAX_SERVICES],
    calls: [None; THREADS],
    sequence: 0,
});

/// Copies between kernel-checked buffers.
///
/// # Safety
/// Both ranges must be mapped, the kernel can reach all RAM, and they mustn't overlap unless
/// they're the same thread's, in which case a torn message is that thread's problem.
unsafe fn copy(from: usize, to: usize, len: usize) {
    if len > 0 {
        // SAFETY: per this function's contract. Bytes are copied with no reference formed,
        // because another thread of the domain may be writing to them.
        unsafe { core::ptr::copy(from as *const u8, to as *mut u8, len) };
    }
}

/// A message is copied by the receiving thread, on its domain's map, where the sender's mappings
/// from `hermes::mm` aren't, and with the lock held, where a fault can't be taken. So those aren't for this.
fn not_in_window(_addr: usize) -> Result<(), Error> {
    #[cfg(CONFIG_MM)]
    if crate::mm::in_window(_addr) {
        return Err(Error::BadAddress);
    }
    Ok(())
}

fn read_name(addr: usize, len: usize) -> Result<([u8; MANIFEST_NAME_LEN], usize), Error> {
    if len == 0 || len > MANIFEST_NAME_LEN {
        return Err(Error::Invalid);
    }
    crate::syscall::check_buffer(addr, len, false)?;
    let mut name = [0; MANIFEST_NAME_LEN];
    // SAFETY: just checked as readable by the caller, and `name` is big enough.
    unsafe { copy(addr, name.as_mut_ptr() as usize, len) };
    Ok((name, len))
}

fn find_service(state: &State, name: &[u8]) -> Option<usize> {
    state
        .services
        .iter()
        .position(|s| s.as_ref().is_some_and(|s| &s.name[..s.name_len] == name))
}

fn add_service(
    state: &mut State,
    name: [u8; MANIFEST_NAME_LEN],
    name_len: usize,
    backend: Backend,
) -> Result<usize, Error> {
    if find_service(state, &name[..name_len]).is_some() {
        return Err(Error::AlreadyExists);
    }
    let slot = state
        .services
        .iter()
        .position(Option::is_none)
        .ok_or(Error::NoResources)?;
    state.services[slot] = Some(Service {
        name,
        name_len,
        backend,
    });
    Ok(slot)
}

fn current_domain(guard: &mut KernelGuard) -> DomainId {
    thread::current_domain(guard).expect("a system call from a thread with no domain")
}

/// The service behind one of a domain's handles.
fn endpoint(guard: &mut KernelGuard, domain: DomainId, handle: usize) -> Result<usize, Error> {
    match domain::object(&mut guard.token, domain, handle) {
        Some(Object::Endpoint(index)) => Ok(index as usize),
        _ => Err(Error::BadHandle),
    }
}

pub(crate) fn register_from_user(name: usize, len: usize) -> Result<usize, Error> {
    let (name, len) = read_name(name, len)?;
    let mut guard = KernelGuard::lock();
    let domain = current_domain(&mut guard);
    let index = add_service(STATE.get(&mut guard.token), name, len, Backend::Domain(domain))?;
    domain::grant_locked(&mut guard.token, domain, Object::Endpoint(index as u16)).map_err(|_| {
        STATE.get(&mut guard.token).services[index] = None;
        Error::NoResources
    })
}

pub(crate) fn lookup_from_user(name: usize, len: usize) -> Result<usize, Error> {
    let (name, len) = read_name(name, len)?;
    let mut guard = KernelGuard::lock();
    let domain = current_domain(&mut guard);
    let index = find_service(STATE.get(&mut guard.token), &name[..len]).ok_or(Error::NotFound)?;
    domain::grant_locked(&mut guard.token, domain, Object::Endpoint(index as u16)).map_err(|_| Error::NoResources)
}

pub(crate) fn call_from_user(handle: usize, message: IpcCall) -> Result<usize, Error> {
    crate::syscall::check_buffer(message.request as usize, message.request_len, false)?;
    crate::syscall::check_buffer(message.reply as usize, message.reply_capacity, true)?;
    not_in_window(message.request as usize)?;
    not_in_window(message.reply as usize)?;
    let index = {
        let mut guard = KernelGuard::lock();
        let domain = current_domain(&mut guard);
        endpoint(&mut guard, domain, handle)?
    };
    call_service(index, message)
}

/// Asks a service from kernel code, by name.
pub fn call(name: &str, request: &[u8], reply: &mut [u8]) -> Result<usize, Error> {
    let index = {
        let mut guard = KernelGuard::lock();
        find_service(STATE.get(&mut guard.token), name.as_bytes()).ok_or(Error::NotFound)?
    };
    call_service(
        index,
        IpcCall {
            request: request.as_ptr(),
            request_len: request.len(),
            reply: reply.as_mut_ptr(),
            reply_capacity: reply.len(),
        },
    )
}

fn call_service(index: usize, message: IpcCall) -> Result<usize, Error> {
    if message.request_len > MAX_MESSAGE {
        return Err(Error::TooBig);
    }
    let mut guard = KernelGuard::lock();
    let backend = STATE
        .get(&mut guard.token)
        .services
        .get(index)
        .copied()
        .flatten()
        .ok_or(Error::ServiceGone)?
        .backend;
    match backend {
        Backend::Function(function) => {
            drop(guard);
            let result = (function.handler)(
                function.arg,
                message.request,
                message.request_len,
                message.reply,
                message.reply_capacity,
            );
            Error::from_wire(result)
        }
        Backend::Domain(_) => {
            let me = kernel(&mut guard).current();
            let state = STATE.get(&mut guard.token);
            state.sequence = state.sequence.wrapping_add(1);
            let sequence = state.sequence;
            state.calls[me.index()] = Some(Call {
                message,
                service: index as u16,
                server: None,
                sequence,
                result: None,
            });
            let queues = &QUEUES[index];
            let servers = queues.servers.get(&mut guard.token) as *mut WaitList;
            // SAFETY: from a live KCell in a static, with the lock held.
            kernel(&mut guard).wake_one(unsafe { &mut *servers });
            // Once woken, the reply or the service's end has left a result.
            let _ = thread::wait(guard, &queues.callers, Timeout::Forever);
            let mut guard = KernelGuard::lock();
            let call = STATE.get(&mut guard.token).calls[me.index()].take();
            call.and_then(|c| c.result).unwrap_or(Err(Error::ServiceGone))
        }
    }
}

pub(crate) fn receive_from_user(handle: usize, buffer: usize, capacity: usize) -> Result<IpcReceived, Error> {
    crate::syscall::check_buffer(buffer, capacity, true)?;
    not_in_window(buffer)?;
    let (index, domain) = {
        let mut guard = KernelGuard::lock();
        let domain = current_domain(&mut guard);
        (endpoint(&mut guard, domain, handle)?, domain)
    };
    loop {
        let mut guard = KernelGuard::lock();
        match STATE.get(&mut guard.token).services[index] {
            Some(service) if service.backend == Backend::Domain(domain) => {}
            // Only the service's own domain can answer it.
            _ => return Err(Error::BadHandle),
        }
        let queues = &QUEUES[index];
        let callers = queues.callers.get(&mut guard.token) as *mut WaitList;
        // SAFETY: from a live KCell in a static, with the lock held.
        let Some(caller) = kernel(&mut guard).take_waiter(unsafe { &mut *callers }) else {
            let _ = thread::wait(guard, &queues.servers, Timeout::Forever);
            continue;
        };
        let me = kernel(&mut guard).current();
        let call = STATE.get(&mut guard.token).calls[caller.index()]
            .as_mut()
            .expect("a thread waiting on a service without a call");
        if call.message.request_len > capacity {
            call.result = Some(Err(Error::TooBig));
            kernel(&mut guard).finish_waiter(caller);
            drop(guard);
            reschedule_after_wake();
            return Err(Error::TooBig);
        }
        call.server = Some(me);
        let received = IpcReceived {
            token: (call.sequence as usize) << 16 | caller.index(),
            request_len: call.message.request_len,
        };
        // SAFETY: the request was checked for the caller, which is blocked with its domain
        // intact, and the buffer just now for this thread.
        unsafe { copy(call.message.request as usize, buffer, call.message.request_len) };
        return Ok(received);
    }
}

fn reschedule_after_wake() {
    let _guard = KernelGuard::lock();
    reschedule_unless_isr();
}

pub(crate) fn reply_from_user(token: usize, reply: usize, len: usize) -> Result<(), Error> {
    crate::syscall::check_buffer(reply, len, false)?;
    not_in_window(reply)?;
    let mut guard = KernelGuard::lock();
    let me = kernel(&mut guard).current();
    let caller = ThreadId((token & 0xffff) as u16);
    let sequence = (token >> 16) as u16;
    let call = STATE
        .get(&mut guard.token)
        .calls
        .get_mut(caller.index())
        .and_then(Option::as_mut)
        .filter(|c| c.server == Some(me) && c.sequence == sequence && c.result.is_none())
        // A stale token, or not this thread's to answer.
        .ok_or(Error::BadHandle)?;
    let result = if len > call.message.reply_capacity || len > MAX_MESSAGE {
        Err(Error::TooBig)
    } else {
        // SAFETY: the reply buffer was checked for the caller, which is blocked with its
        // domain intact, and `reply` just now for this thread.
        unsafe { copy(reply, call.message.reply as usize, len) };
        Ok(len)
    };
    call.result = Some(result);
    kernel(&mut guard).finish_waiter(caller);
    reschedule_unless_isr();
    result.map(|_| ())
}

/// A thread is gone. Whatever it was serving gets an error, so its caller doesn't wait forever,
/// and whatever it was calling has no one to answer to.
pub(crate) fn thread_ended(guard: &mut KernelGuard, id: ThreadId) {
    let state = STATE.get(&mut guard.token);
    state.calls[id.index()] = None;
    for caller in 0..THREADS {
        let state = STATE.get(&mut guard.token);
        if let Some(call) = state.calls[caller].as_mut()
            && call.server == Some(id)
            && call.result.is_none()
        {
            call.result = Some(Err(Error::ServiceGone));
            kernel(guard).finish_waiter(ThreadId(caller as u16));
        }
    }
}

/// Goes through the services registered now, by name. A name is whatever the module that made it
/// chose, so it isn't necessarily fit to print.
pub fn for_each_service(mut visit: impl FnMut(&[u8])) {
    for index in 0..MAX_SERVICES {
        let service = {
            let mut guard = KernelGuard::lock();
            STATE.get(&mut guard.token).services[index]
        };
        if let Some(service) = service {
            visit(&service.name[..service.name_len]);
        }
    }
}

/// A domain is going away. Its services end, and those waiting on them get an error.
#[cfg_attr(not(CONFIG_LOADER), allow(dead_code))]
pub(crate) fn domain_ended(domain: DomainId) {
    let mut guard = KernelGuard::lock();
    for index in 0..MAX_SERVICES {
        let state = STATE.get(&mut guard.token);
        if state.services[index].is_some_and(|s| s.backend == Backend::Domain(domain)) {
            close(&mut guard, index);
        }
    }
    reschedule_unless_isr();
}

#[cfg_attr(not(CONFIG_LOADER), allow(dead_code))]
fn close(guard: &mut KernelGuard, index: usize) {
    STATE.get(&mut guard.token).services[index] = None;
    domain::revoke_endpoint(&mut guard.token, index as u16);
    for call in STATE.get(&mut guard.token).calls.iter_mut().flatten() {
        if call.service as usize == index && call.result.is_none() {
            call.result = Some(Err(Error::ServiceGone));
        }
    }
    let queues = &QUEUES[index];
    let callers = queues.callers.get(&mut guard.token) as *mut WaitList;
    // SAFETY: from a live KCell in a static, with the lock held.
    kernel(guard).wake_all(unsafe { &mut *callers });
    // Callers already picked up by a server are no longer on the list.
    for caller in 0..THREADS {
        let matches = STATE.get(&mut guard.token).calls[caller]
            .is_some_and(|c| c.service as usize == index && c.server.is_some());
        if matches {
            kernel(guard).finish_waiter(ThreadId(caller as u16));
        }
    }
}

/// Offers a driver's function as a service. Returns a handle for [`unregister_function`].
#[cfg_attr(not(CONFIG_LOADER), allow(dead_code))]
pub(crate) fn register_function(name: &[u8], handler: DriverServiceHandler, arg: usize) -> Result<usize, Error> {
    if name.is_empty() || name.len() > MANIFEST_NAME_LEN {
        return Err(Error::Invalid);
    }
    let mut stored = [0; MANIFEST_NAME_LEN];
    stored[..name.len()].copy_from_slice(name);
    let mut guard = KernelGuard::lock();
    add_service(
        STATE.get(&mut guard.token),
        stored,
        name.len(),
        Backend::Function(DriverFunction { handler, arg }),
    )
}

#[cfg_attr(not(CONFIG_LOADER), allow(dead_code))]
pub(crate) fn unregister_function(handle: usize) {
    let mut guard = KernelGuard::lock();
    if handle < MAX_SERVICES {
        close(&mut guard, handle);
    }
}

/// True if a service's function is in `start..end`, so its code can't be unloaded yet.
#[cfg_attr(not(CONFIG_LOADER), allow(dead_code))]
pub(crate) fn any_function_in(start: usize, end: usize) -> bool {
    let mut guard = KernelGuard::lock();
    STATE
        .get(&mut guard.token)
        .services
        .iter()
        .flatten()
        .any(|s| match s.backend {
            Backend::Function(function) => (start..end).contains(&(function.handler as *const () as usize)),
            Backend::Domain(_) => false,
        })
}
