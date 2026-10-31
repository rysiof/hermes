//! Log messages from user mode and loaded drivers: text, as these have no dictionary here.
//!
//! Nothing here trusts what it's given, and a domain only gets so many messages a second. That
//! goes for the messages themselves as much as the pointers: text is copied and made harmless
//! before it's logged, and all a flood achieves is to use up the flooder's own allowance.

use super::{Level, MAX_MESSAGE, USER_LIMITED, compiled_in};
use crate::domain::DomainId;
use crate::lock::{KCell, KernelGuard};
use crate::syscall::check_buffer;
use core::sync::atomic::Ordering;
use hermes_abi::{Error, LOG_MODULE_NAME_LEN, LogWrite};
#[cfg(not(target_has_atomic = "ptr"))]
use hermes_arch_api::atomic::*;
use hermes_kcore::log::rate::TokenBucket;
use hermes_kcore::log::record::sanitize;

crate::log_module!(user, Debug);

const DOMAINS: usize = hermes_config::MAX_DOMAINS as usize;

static BUCKETS: KCell<[TokenBucket; DOMAINS]> = KCell::new([TokenBucket::new(); DOMAINS]);

/// A domain's slot has a new owner, who shouldn't pay for what the last one did.
pub(crate) fn domain_created(token: &mut crate::lock::Token, domain: DomainId) {
    BUCKETS.get(token)[domain.0 as usize] = TokenBucket::new();
}

/// Whether the current thread's domain may log another message now.
fn within_rate(now: u64) -> bool {
    let mut guard = KernelGuard::lock();
    let domain = crate::thread::current_domain(&mut guard).expect("a system call from a thread with no domain");
    let bucket = &mut BUCKETS.get(&mut guard.token)[domain.0 as usize];
    bucket.allow(
        now,
        hermes_config::LOG_USER_RATE,
        hermes_config::LOG_USER_BURST,
        super::TICK_HZ,
    )
}

/// Copies from memory that's been checked, with no reference formed, as another thread of the
/// domain may be writing to it.
fn copy_in(addr: usize, out: &mut [u8]) {
    for (i, byte) in out.iter_mut().enumerate() {
        // SAFETY: the caller checked the range, of which this is part, so it's mapped.
        *byte = unsafe { ((addr + i) as *const u8).read_volatile() };
    }
}

/// Whether a message of this level, from outside the kernel's own code, goes anywhere. They all
/// share one module's filter, named `user`.
pub(crate) fn wanted(level: Level) -> bool {
    compiled_in(level, __HERMES_LOG_CEILING) && __HERMES_LOG_MODULE.passes(level)
}

/// `sys::LOG_WRITE`. Bad pointers are errors even when the message would be dropped anyway.
pub(crate) fn write_from_user(call: LogWrite) -> Result<usize, Error> {
    let level = Level::from_raw(call.level).ok_or(Error::Invalid)?;
    if call.module_len == 0 || call.module_len > LOG_MODULE_NAME_LEN {
        return Err(Error::Invalid);
    }
    check_buffer(call.module as usize, call.module_len, false)?;
    check_buffer(call.text as usize, call.text_len, false)?;
    if !wanted(level) {
        return Ok(0);
    }
    if !within_rate(crate::time::now()) {
        USER_LIMITED.fetch_add(1, Ordering::Relaxed);
        return Ok(0);
    }
    let mut name = [0; LOG_MODULE_NAME_LEN];
    let name = &mut name[..call.module_len];
    copy_in(call.module as usize, name);
    let mut text = [0; MAX_MESSAGE];
    let text = &mut text[..call.text_len.min(MAX_MESSAGE)];
    copy_in(call.text as usize, text);
    super::log_raw(level, sanitize(name), sanitize(text));
    Ok(1)
}
