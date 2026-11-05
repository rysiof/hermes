//! Kernel objects kept inside C ones: a mutex in `pthread_mutex_t` and `hermes_mutex_t`, a condition
//! variable in `pthread_cond_t` and `hermes_condvar_t`, a semaphore in `sem_t` and `hermes_sem_t`.
//!
//! Each C object starts with a state word. Zero is what static initializers and `memset` make, and the
//! object is set up at its first use, under the kernel lock so that two threads can't both. [`LIVE`] is
//! set up, [`GONE`] destroyed, and anything else isn't one of these, which POSIX lets a call say with
//! EINVAL. The kernel object is then used where it is, as `&'static`: C's rules already say an object
//! mustn't move, or go, while anything uses or waits on it.

use crate::errno::code;
use core::ffi::c_int;
use hermes::lock::KernelGuard;
use hermes::sync::{CondVar, Mutex, MutexError, Semaphore, WaitError};
use hermes::time::Timeout;

pub const LIVE: u32 = 0x4865_726d;
pub const GONE: u32 = 0x676f_6e65;

/// What `lib/c/include/hermes/_cdefs.h` keeps room for, in 8-byte words.
pub const KMUTEX_WORDS: usize = 6;
pub const KCONDVAR_WORDS: usize = 2;
pub const KSEM_WORDS: usize = 4;

const _: () = assert!(size_of::<Mutex>() <= KMUTEX_WORDS * 8 && align_of::<Mutex>() <= 8);
const _: () = assert!(size_of::<CondVar>() <= KCONDVAR_WORDS * 8 && align_of::<CondVar>() <= 8);
const _: () = assert!(size_of::<Semaphore>() <= KSEM_WORDS * 8 && align_of::<Semaphore>() <= 8);

/// The layout of `pthread_mutex_t` and `hermes_mutex_t`.
#[repr(C, align(8))]
pub struct CMutex {
    pub state: u32,
    pub kind: c_int,
    k: [u64; KMUTEX_WORDS],
}

/// The layout of `pthread_cond_t` and `hermes_condvar_t`.
#[repr(C, align(8))]
pub struct CCondVar {
    pub state: u32,
    pub clock: c_int,
    k: [u64; KCONDVAR_WORDS],
}

/// The layout of `sem_t` and `hermes_sem_t`.
#[repr(C, align(8))]
pub struct CSem {
    pub state: u32,
    pub named: u32,
    k: [u64; KSEM_WORDS],
}

/// One of the three, with how its kernel object's made.
pub trait Holder {
    type Object: 'static;
    fn state(&mut self) -> &mut u32;
    fn storage(&mut self) -> *mut Self::Object;
    /// Sets up what's beyond the state word for a first use with no initializer.
    fn fresh(&mut self) -> Self::Object;
}

impl Holder for CMutex {
    type Object = Mutex;
    fn state(&mut self) -> &mut u32 {
        &mut self.state
    }
    fn storage(&mut self) -> *mut Mutex {
        self.k.as_mut_ptr().cast()
    }
    fn fresh(&mut self) -> Mutex {
        self.kind = 0;
        Mutex::new()
    }
}

impl Holder for CCondVar {
    type Object = CondVar;
    fn state(&mut self) -> &mut u32 {
        &mut self.state
    }
    fn storage(&mut self) -> *mut CondVar {
        self.k.as_mut_ptr().cast()
    }
    fn fresh(&mut self) -> CondVar {
        self.clock = 0;
        CondVar::new()
    }
}

impl Holder for CSem {
    type Object = Semaphore;
    fn state(&mut self) -> &mut u32 {
        &mut self.state
    }
    fn storage(&mut self) -> *mut Semaphore {
        self.k.as_mut_ptr().cast()
    }
    fn fresh(&mut self) -> Semaphore {
        // A zeroed semaphore is one with nothing in it.
        Semaphore::new(0, SEM_VALUE_MAX)
    }
}

pub const SEM_VALUE_MAX: u32 = i32::MAX as u32;

#[cfg_attr(not(CONFIG_POSIX_SEMAPHORES), allow(dead_code))]
impl CSem {
    /// What a static `sem_t` of the library's own starts as, before it's set up.
    pub const fn zeroed() -> Self {
        Self {
            state: 0,
            named: 0,
            k: [0; KSEM_WORDS],
        }
    }

    /// Puts `semaphore` in, as a first use would, for a caller that holds the kernel lock already.
    ///
    /// # Safety
    /// Nothing uses what was there.
    pub unsafe fn k_write(&mut self, semaphore: Semaphore) {
        // SAFETY: the storage is big and aligned enough, as asserted above; the caller says it's unused.
        unsafe { self.storage().write(semaphore) };
    }
}

/// The kernel object in `holder`, set up first if it's zeroed, or EINVAL if it's not one at all.
///
/// # Safety
/// `holder` is null or points at one of these that C has, which stays where it is while it's used.
pub unsafe fn object<H: Holder>(holder: *mut H) -> Result<&'static H::Object, c_int> {
    if holder.is_null() {
        return Err(code::EINVAL);
    }
    let _guard = KernelGuard::lock();
    // SAFETY: as the caller says; the kernel lock keeps another thread from setting it up at once.
    let holder = unsafe { &mut *holder };
    match *holder.state() {
        LIVE => {}
        0 => {
            let fresh = holder.fresh();
            // SAFETY: the storage is big and aligned enough, by the assertions above, and unused.
            unsafe { holder.storage().write(fresh) };
            *holder.state() = LIVE;
        }
        _ => return Err(code::EINVAL),
    }
    // SAFETY: set up, above or before; C keeps it there for as long as it's used.
    Ok(unsafe { &*holder.storage() })
}

/// Sets `holder` up with `value`, whatever was there, as an init call does.
///
/// # Safety
/// As for [`object`], and nothing may be using what was there.
pub unsafe fn init<H: Holder>(holder: *mut H, value: H::Object) -> Result<&'static H::Object, c_int> {
    if holder.is_null() {
        return Err(code::EINVAL);
    }
    let _guard = KernelGuard::lock();
    // SAFETY: as the caller says.
    let holder = unsafe { &mut *holder };
    // SAFETY: as in `object`.
    unsafe { holder.storage().write(value) };
    *holder.state() = LIVE;
    // SAFETY: just set up.
    Ok(unsafe { &*holder.storage() })
}

/// Marks `holder` destroyed, so that using it again is EINVAL until it's set up again.
///
/// # Safety
/// As for [`object`].
pub unsafe fn destroy<H: Holder>(holder: *mut H) {
    let _guard = KernelGuard::lock();
    // SAFETY: as the caller says.
    *unsafe { &mut *holder }.state() = GONE;
}

/// What a kernel wait's failure is as an errno, for a call that was asked to wait.
pub fn wait_error(error: WaitError) -> c_int {
    match error {
        WaitError::WouldBlock => code::EBUSY,
        WaitError::TimedOut => code::ETIMEDOUT,
    }
}

pub fn mutex_error(error: MutexError) -> c_int {
    match error {
        MutexError::Wait(wait) => wait_error(wait),
        MutexError::NotOwner => code::EPERM,
        MutexError::Recursive | MutexError::Deadlock => code::EDEADLK,
    }
}

/// A hermes.h timeout, in milliseconds, as the kernel's: negative is forever.
pub fn timeout_ms(ms: i32) -> Timeout {
    match ms {
        0 => Timeout::NoWait,
        ms if ms < 0 => Timeout::Forever,
        ms => Timeout::from_millis(ms as u64),
    }
}

/// hermes.h's errors for a wait: -EBUSY for one that couldn't, -EAGAIN for one that ran out of time.
fn native_wait(error: WaitError) -> c_int {
    match error {
        WaitError::WouldBlock => -code::EBUSY,
        WaitError::TimedOut => -code::EAGAIN,
    }
}

/// The sizes the Rust side has for the C types, which `check_abi` compares with C's.
#[unsafe(no_mangle)]
static __hermes_abi_sizes: [usize; 3] = [size_of::<CMutex>(), size_of::<CCondVar>(), size_of::<CSem>()];

unsafe extern "C" {
    /// C's `sizeof` of the same three, from `lib/c/libc/abi.c`.
    static __hermes_c_sizes: [usize; 3];
}

/// Stops before C runs if the C library's headers and this disagree on a type's size.
pub fn check_abi() {
    // SAFETY: a constant C defines.
    let c = unsafe { __hermes_c_sizes };
    assert_eq!(
        c, __hermes_abi_sizes,
        "C's sizes of pthread_mutex_t, pthread_cond_t and sem_t aren't Rust's"
    );
}

#[unsafe(no_mangle)]
unsafe extern "C" fn hermes_mutex_init(mutex: *mut CMutex) -> c_int {
    // SAFETY: C's object, as hermes.h says it must be.
    match unsafe { init(mutex, Mutex::new()) } {
        Ok(_) => 0,
        Err(error) => -error,
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn hermes_mutex_lock(mutex: *mut CMutex, timeout: i32) -> c_int {
    // SAFETY: as above.
    let mutex = match unsafe { object(mutex) } {
        Ok(mutex) => mutex,
        Err(error) => return -error,
    };
    match mutex.lock(timeout_ms(timeout)) {
        Ok(()) => 0,
        Err(MutexError::Wait(wait)) => native_wait(wait),
        Err(error) => -mutex_error(error),
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn hermes_mutex_unlock(mutex: *mut CMutex) -> c_int {
    // SAFETY: as above.
    let mutex = match unsafe { object(mutex) } {
        Ok(mutex) => mutex,
        Err(error) => return -error,
    };
    match mutex.unlock() {
        Ok(()) => 0,
        Err(error) => -mutex_error(error),
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn hermes_sem_init(sem: *mut CSem, initial: u32, limit: u32) -> c_int {
    if limit == 0 || initial > limit {
        return -code::EINVAL;
    }
    // SAFETY: as above.
    match unsafe { init(sem, Semaphore::new(initial, limit)) } {
        Ok(_) => 0,
        Err(error) => -error,
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn hermes_sem_take(sem: *mut CSem, timeout: i32) -> c_int {
    // SAFETY: as above.
    let sem = match unsafe { object(sem) } {
        Ok(sem) => sem,
        Err(error) => return -error,
    };
    match sem.take(timeout_ms(timeout)) {
        Ok(()) => 0,
        Err(error) => native_wait(error),
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn hermes_sem_give(sem: *mut CSem) {
    // SAFETY: as above.
    if let Ok(sem) = unsafe { object(sem) } {
        sem.give();
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn hermes_sem_count(sem: *mut CSem) -> u32 {
    // SAFETY: as above.
    unsafe { object(sem) }.map_or(0, |sem| sem.count())
}

#[unsafe(no_mangle)]
unsafe extern "C" fn hermes_condvar_init(condvar: *mut CCondVar) -> c_int {
    // SAFETY: as above.
    match unsafe { init(condvar, CondVar::new()) } {
        Ok(_) => 0,
        Err(error) => -error,
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn hermes_condvar_wait(condvar: *mut CCondVar, mutex: *mut CMutex, timeout: i32) -> c_int {
    // SAFETY: as above, for both.
    let (condvar, mutex) = match unsafe { (object(condvar), object(mutex)) } {
        (Ok(condvar), Ok(mutex)) => (condvar, mutex),
        (Err(error), _) | (_, Err(error)) => return -error,
    };
    match condvar.wait(mutex, timeout_ms(timeout)) {
        Ok(()) => 0,
        Err(MutexError::Wait(wait)) => native_wait(wait),
        Err(error) => -mutex_error(error),
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn hermes_condvar_signal(condvar: *mut CCondVar) -> c_int {
    // SAFETY: as above.
    match unsafe { object(condvar) } {
        Ok(condvar) => {
            condvar.notify_one();
            0
        }
        Err(error) => -error,
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn hermes_condvar_broadcast(condvar: *mut CCondVar) -> c_int {
    // SAFETY: as above.
    match unsafe { object(condvar) } {
        Ok(condvar) => {
            condvar.notify_all();
            0
        }
        Err(error) => -error,
    }
}
