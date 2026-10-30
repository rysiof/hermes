//! Interrupt connection and dispatch.

use crate::lock::{KCell, KernelGuard};
use core::sync::atomic::{AtomicU32, Ordering};
use hermes_config::NUM_IRQS;
use hermes_drivers::intc::{Controller, Intc};

const LINES: usize = NUM_IRQS as usize;

type Handler = Option<fn()>;

static TABLE: KCell<[Handler; LINES]> = KCell::new([None; LINES]);
static NESTING: AtomicU32 = AtomicU32::new(0);

/// One `irq_connect!`, stored in a linker section and applied during boot.
pub struct IrqRecord {
    pub line: u32,
    pub priority: u8,
    pub handler: fn(),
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
    handler: || {},
};

/// Why a line couldn't be connected.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ConnectError {
    OutOfRange,
    AlreadyConnected,
}

/// Connects `handler` to a line and enables it. Devicetree-described devices should
/// prefer `irq_connect!`, which takes the line and priority from their node.
pub fn connect(line: u32, priority: u8, handler: fn()) -> Result<(), ConnectError> {
    let mut guard = KernelGuard::lock();
    let table = TABLE.get(&mut guard.token);
    let entry = table.get_mut(line as usize).ok_or(ConnectError::OutOfRange)?;
    if entry.is_some() {
        return Err(ConnectError::AlreadyConnected);
    }
    *entry = Some(handler);
    Intc::enable(line, priority);
    Ok(())
}

/// Disables a line and forgets its handler.
pub fn disconnect(line: u32) {
    let mut guard = KernelGuard::lock();
    if let Some(entry) = TABLE.get(&mut guard.token).get_mut(line as usize) {
        *entry = None;
        Intc::disable(line);
    }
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
        connect(record.line, record.priority, record.handler).expect("bad irq_connect! record");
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

/// True inside an interrupt handler.
pub fn in_isr() -> bool {
    NESTING.load(Ordering::Relaxed) > 0
}

/// Runs on the interrupt stack with interrupts masked.
#[unsafe(no_mangle)]
extern "C" fn hermes_irq(cause: usize) {
    NESTING.fetch_add(1, Ordering::Relaxed);
    #[cfg(CONFIG_IRQ_TEST_HOOK)]
    run_test_hook();
    if let Some(line) = Intc::claim(cause) {
        let handler = {
            let mut guard = KernelGuard::lock();
            TABLE.get(&mut guard.token).get(line as usize).copied().flatten()
        };
        match handler {
            Some(handler) => handler(),
            None => panic!("interrupt on unconnected line {}", line),
        }
        Intc::complete(line);
    }
    NESTING.fetch_sub(1, Ordering::Relaxed);
}

/// Runs on the interrupted stack, as the last step of interrupt handling.
#[unsafe(no_mangle)]
extern "C" fn hermes_irq_exit() {
    #[cfg(CONFIG_MULTITHREADING)]
    if !in_isr() {
        crate::thread::irq_exit_reschedule();
    }
}

/// An unrecoverable CPU exception.
#[unsafe(no_mangle)]
extern "C" fn hermes_fatal(cause: usize, address: usize) -> ! {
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
                handler: $handler,
            };
        };
    };
}
