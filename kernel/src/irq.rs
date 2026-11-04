//! Interrupt connection and dispatch.

use crate::lock::{KCell, KernelGuard};
use crate::{Arch, Cpu};
use core::sync::atomic::{AtomicU32, Ordering};
#[cfg(not(target_has_atomic = "ptr"))]
use hermes_arch_api::atomic::*;
use hermes_config::NUM_IRQS;
use hermes_drivers::intc::{Controller, Intc};
pub use hermes_kcore::irq::{ConnectError, IrqClaim, IrqHandle};
use hermes_kcore::irq::{DispatchVerdict, IrqTable, LineChange};

const LINES: usize = NUM_IRQS as usize;
const SLOTS: usize = hermes_config::IRQ_MAX_HANDLERS as usize;

/// A connected interrupt handler.
#[derive(Clone, Copy)]
pub enum Handler {
    /// The only handler of its line.
    Exclusive(fn()),
    /// One of the sources of a shared line, with an argument to tell them apart.
    Shared(fn(usize) -> IrqClaim, usize),
    /// As `Shared`, from a loaded driver: non-zero means it handled the interrupt.
    SharedC(extern "C" fn(usize) -> u32, usize),
}

impl Handler {
    /// Where the handler's code is, so that unloading it can check it's disconnected.
    pub fn code_address(self) -> usize {
        match self {
            Handler::Exclusive(f) => f as *const () as usize,
            Handler::Shared(f, _) => f as *const () as usize,
            Handler::SharedC(f, _) => f as *const () as usize,
        }
    }

    fn call(self) -> bool {
        match self {
            Handler::Exclusive(f) => {
                f();
                true
            }
            Handler::Shared(f, arg) => f(arg) == IrqClaim::Handled,
            Handler::SharedC(f, arg) => f(arg) != 0,
        }
    }
}

static TABLE: KCell<IrqTable<Handler, LINES, SLOTS>> = KCell::new(IrqTable::new(hermes_config::IRQ_STORM_LIMIT));
/// How deep in interrupt handlers each CPU is.
static NESTING: [AtomicU32; hermes_config::MP_MAX_NUM_CPUS as usize] =
    [const { AtomicU32::new(0) }; hermes_config::MP_MAX_NUM_CPUS as usize];

fn nesting() -> &'static AtomicU32 {
    &NESTING[Cpu::cpu_id()]
}

/// One `irq_connect!`, stored in a linker section and applied during boot.
pub struct IrqRecord {
    pub line: u32,
    pub priority: u8,
    pub handler: Handler,
}

// Named so that a host linker, with no script of ours, provides these bounds itself.
unsafe extern "C" {
    static __start_hermes_irq_records: u8;
    static __stop_hermes_irq_records: u8;
}

fn records() -> &'static [IrqRecord] {
    // SAFETY: the linker script brackets the section holding only `IrqRecord`s
    // placed by `irq_connect!`.
    unsafe {
        let start = (&raw const __start_hermes_irq_records).cast::<IrqRecord>();
        let end = (&raw const __stop_hermes_irq_records).cast::<IrqRecord>();
        core::slice::from_raw_parts(start, end.offset_from(start) as usize)
    }
}

const NOT_A_LINE: u32 = u32::MAX;

/// A host link only defines a section's bounds if the section exists, so there's always
/// one record, which `init` skips.
#[used]
#[unsafe(link_section = "hermes_irq_records")]
static SENTINEL: IrqRecord = IrqRecord {
    line: NOT_A_LINE,
    priority: 0,
    handler: Handler::Exclusive(|| {}),
};

fn apply(line: u32, priority: u8, change: LineChange) {
    match change {
        LineChange::Enable => Intc::enable(line, priority),
        LineChange::Disable => Intc::disable(line),
        LineChange::Unchanged => {}
    }
}

/// Connects the only handler of a line and enables it. Devicetree-described devices should
/// prefer `irq_connect!`, which takes the line and priority from their node.
pub fn connect(line: u32, priority: u8, handler: fn()) -> Result<IrqHandle, ConnectError> {
    let mut guard = KernelGuard::lock();
    let (handle, change) =
        TABLE
            .get(&mut guard.token)
            .connect_exclusive(line, priority, Handler::Exclusive(handler))?;
    apply(line, priority, change);
    Ok(handle)
}

/// Adds a source to a shared line, enabling the line if it's the first. All of a line's
/// handlers run on each of its interrupts, and each must check its own device, so `arg`
/// is there to tell one instance of a driver from another.
pub fn connect_shared(
    line: u32,
    priority: u8,
    handler: fn(usize) -> IrqClaim,
    arg: usize,
) -> Result<IrqHandle, ConnectError> {
    connect_shared_raw(line, priority, Handler::Shared(handler, arg))
}

#[doc(hidden)]
pub fn connect_shared_raw(line: u32, priority: u8, handler: Handler) -> Result<IrqHandle, ConnectError> {
    let mut guard = KernelGuard::lock();
    let (handle, change) = TABLE.get(&mut guard.token).connect_shared(line, priority, handler)?;
    apply(line, priority, change);
    Ok(handle)
}

/// Removes one connection, disabling the line if it was the last. Once this returns the
/// handler can't start again, though on boards with nested interrupts it may be running.
pub fn disconnect_handle(handle: IrqHandle) {
    let mut guard = KernelGuard::lock();
    let change = TABLE.get(&mut guard.token).disconnect(handle);
    apply(handle.line, 0, change);
}

/// Disables a line and forgets all its handlers.
pub fn disconnect(line: u32) {
    let mut guard = KernelGuard::lock();
    let change = TABLE.get(&mut guard.token).disconnect_line(line);
    apply(line, 0, change);
}

/// Disables every line, for handing the machine to another image. What's connected stays in the table, as
/// nothing of this image runs again.
pub(crate) fn disable_all() {
    for line in 0..NUM_IRQS {
        Intc::disable(line);
    }
}

/// How many interrupts on `line` no handler has claimed.
pub fn unclaimed_count(line: u32) -> u32 {
    let mut guard = KernelGuard::lock();
    TABLE.get(&mut guard.token).total_unclaimed(line)
}

/// True if any connected handler's code is in `start..end`.
pub fn any_handler_in(start: usize, end: usize) -> bool {
    let mut guard = KernelGuard::lock();
    TABLE
        .get(&mut guard.token)
        .any(|h| (start..end).contains(&h.code_address()))
}

/// Fires the soft line, which is how tests and software-only events raise interrupts.
pub fn raise_soft() {
    Intc::raise_soft();
}

/// The soft line's number on this board.
pub const SOFT_LINE: u32 = Intc::SOFT_LINE;

pub(crate) fn init() {
    Intc::init();
    for record in records().iter().filter(|r| r.line != NOT_A_LINE) {
        let mut guard = KernelGuard::lock();
        let table = TABLE.get(&mut guard.token);
        let result = match record.handler {
            Handler::Exclusive(_) => table.connect_exclusive(record.line, record.priority, record.handler),
            _ => table.connect_shared(record.line, record.priority, record.handler),
        };
        let (_, change) = result.expect("bad irq_connect! record");
        apply(record.line, record.priority, change);
    }
}

#[cfg(CONFIG_IRQ_TEST_HOOK)]
static TEST_HOOK: KCell<Option<fn()>> = KCell::new(None);

/// Runs `hook` during every interrupt from now on, until replaced.
#[cfg(CONFIG_IRQ_TEST_HOOK)]
pub fn set_test_hook(hook: Option<fn()>) {
    let mut guard = KernelGuard::lock();
    *TEST_HOOK.get(&mut guard.token) = hook;
}

#[cfg(CONFIG_IRQ_TEST_HOOK)]
fn run_test_hook() {
    let hook = {
        let mut guard = KernelGuard::lock();
        *TEST_HOOK.get(&mut guard.token)
    };
    if let Some(hook) = hook {
        hook();
    }
}

#[cfg(CONFIG_IRQ_TEST_HOOK)]
static EXIT_TEST_HOOK: KCell<Option<fn()>> = KCell::new(None);
#[cfg(CONFIG_IRQ_TEST_HOOK)]
static SYSCALL_TEST_HOOK: KCell<Option<fn()>> = KCell::new(None);

/// Runs `hook` as each interrupt ends, back on the interrupted stack, until replaced.
#[cfg(CONFIG_IRQ_TEST_HOOK)]
pub fn set_exit_test_hook(hook: Option<fn()>) {
    let mut guard = KernelGuard::lock();
    *EXIT_TEST_HOOK.get(&mut guard.token) = hook;
}

/// Runs `hook` at the start of each system call, as the call itself would run, until replaced.
#[cfg(CONFIG_IRQ_TEST_HOOK)]
pub fn set_syscall_test_hook(hook: Option<fn()>) {
    let mut guard = KernelGuard::lock();
    *SYSCALL_TEST_HOOK.get(&mut guard.token) = hook;
}

#[cfg(all(CONFIG_IRQ_TEST_HOOK, CONFIG_USERSPACE))]
pub(crate) fn run_syscall_test_hook() {
    let hook = {
        let mut guard = KernelGuard::lock();
        *SYSCALL_TEST_HOOK.get(&mut guard.token)
    };
    if let Some(hook) = hook {
        hook();
    }
}

/// True inside an interrupt handler.
pub fn in_isr() -> bool {
    // A thread could be moved between finding out which CPU it's on and looking at that CPU's count,
    // which by then could be anyone's handler.
    #[cfg(CONFIG_SMP)]
    let key = Cpu::irq_lock();
    let nested = nesting().load(Ordering::Relaxed) > 0;
    #[cfg(CONFIG_SMP)]
    Cpu::irq_unlock(key);
    nested
}

/// Runs every handler of `line`, looking each one up afresh so that none runs after being
/// disconnected. The lock isn't held across a handler.
fn dispatch(line: u32) {
    let mut cursor = 0;
    let mut ran = false;
    let mut claimed = false;
    loop {
        let next = {
            let mut guard = KernelGuard::lock();
            TABLE.get(&mut guard.token).next(line, cursor)
        };
        let Some((after, handler)) = next else {
            break;
        };
        cursor = after;
        ran = true;
        claimed |= handler.call();
    }
    assert!(ran, "interrupt on unconnected line {}", line);
    let mut guard = KernelGuard::lock();
    if TABLE.get(&mut guard.token).report(line, claimed) == DispatchVerdict::Storm {
        Intc::disable(line);
        drop(guard);
        crate::println!("irq: masking line {}: nothing claims its interrupts", line);
    }
}

/// Runs on the interrupt stack with interrupts masked.
#[unsafe(no_mangle)]
extern "C" fn hermes_irq(cause: usize) {
    nesting().fetch_add(1, Ordering::Relaxed);
    // On ports whose idle wait takes interrupts straight away, this is the first the system hears
    // of waking up, and the handler may need the devices it's about to touch.
    #[cfg(CONFIG_PM)]
    crate::pm::system::wake();
    #[cfg(CONFIG_IRQ_TEST_HOOK)]
    run_test_hook();
    if let Some(line) = Intc::claim(cause) {
        #[cfg(CONFIG_TELEMETRY)]
        crate::telemetry::on_irq(line);
        #[cfg(CONFIG_TRACING)]
        crate::tracing::on_irq_enter(line);
        dispatch(line);
        #[cfg(CONFIG_TRACING)]
        crate::tracing::on_irq_exit(line);
        Intc::complete(line);
    }
    nesting().fetch_sub(1, Ordering::Relaxed);
}

/// Runs on the interrupted stack, as the last step of interrupt handling.
#[unsafe(no_mangle)]
extern "C" fn hermes_irq_exit() {
    #[cfg(CONFIG_IRQ_TEST_HOOK)]
    {
        let hook = {
            let mut guard = KernelGuard::lock();
            *EXIT_TEST_HOOK.get(&mut guard.token)
        };
        if let Some(hook) = hook {
            hook();
        }
    }
    #[cfg(CONFIG_MULTITHREADING)]
    if !in_isr() {
        crate::thread::irq_exit_reschedule();
    }
}

/// An unrecoverable CPU exception.
#[unsafe(no_mangle)]
extern "C" fn hermes_fatal(cause: usize, address: usize) -> ! {
    #[cfg(CONFIG_DEBUG_COREDUMP)]
    crate::coredump::cpu_exception();
    panic!("fatal CPU exception: cause {:#x} at {:#x}", cause, address);
}

/// Connects a handler to the interrupt of a devicetree node.
#[macro_export]
macro_rules! irq_connect {
    ($node:path, $handler:path) => {
        const _: () = {
            use $node as node;

            #[used]
            #[unsafe(link_section = "hermes_irq_records")]
            static RECORD: $crate::irq::IrqRecord = $crate::irq::IrqRecord {
                line: node::IRQ,
                priority: node::IRQ_PRIORITY,
                handler: $crate::irq::Handler::Exclusive($handler),
            };
        };
    };
}

/// Connects a handler to a shared line during boot: either a devicetree node's interrupt,
/// where several nodes may name the same pin, or an explicit line and priority.
#[macro_export]
macro_rules! irq_connect_shared {
    ($node:path, $handler:path, $arg:expr) => {
        const _: () = {
            use $node as node;
            $crate::irq_connect_shared!(line = node::IRQ, priority = node::IRQ_PRIORITY, $handler, $arg);
        };
    };
    (line = $line:expr, priority = $priority:expr, $handler:path, $arg:expr) => {
        const _: () = {
            #[used]
            #[unsafe(link_section = "hermes_irq_records")]
            static RECORD: $crate::irq::IrqRecord = $crate::irq::IrqRecord {
                line: $line,
                priority: $priority,
                handler: $crate::irq::Handler::Shared($handler, $arg),
            };
        };
    };
}
