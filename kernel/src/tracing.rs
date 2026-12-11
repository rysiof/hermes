//! A record of what the kernel did, from hooks in the context switch and interrupt paths, and with
//! `CONFIG_TRACING_CTF` in semaphores and mutexes too.
//!
//! Without `CONFIG_TRACING_CTF` it's Hermes's own ring of binary records:
//!
//! ```ignore
//! hermes::tracing::event(MY_MARKER, value);
//! while let Some(record) = hermes::tracing::next() {
//!     send_to_host(&record.to_bytes());
//! }
//! ```
//!
//! With it, each hook writes Zephyr's CTF event (`hermes_kcore::ctf`) to a backend there and then, with
//! interrupts masked, as Zephyr's `TRACING_SYNC` does: the UART chosen as `hermes,tracing-uart`
//! (`CONFIG_TRACING_BACKEND_UART`) or a buffer in RAM (`CONFIG_TRACING_BACKEND_RAM`), for a debugger or
//! the test bench to take out. Either is read with Zephyr's own metadata. See §7.76 of the design.

#[cfg(CONFIG_MULTITHREADING)]
use hermes_kcore::ThreadId;

#[cfg(not(CONFIG_TRACING_CTF))]
pub use ring::*;

#[cfg(not(CONFIG_TRACING_CTF))]
mod ring {
    #[cfg(CONFIG_MULTITHREADING)]
    use super::ThreadId;
    use crate::lock::{KCell, KernelGuard};
    use hermes_kcore::trace::TraceRing;
    pub use hermes_kcore::trace::{Event, Record};

    const RECORDS: usize = hermes_config::TRACING_BUFFER_RECORDS as usize;

    static RING: KCell<TraceRing<RECORDS>> = KCell::new(TraceRing::new());

    fn add(event: Event) {
        // Interrupt handlers and switches can be nested in anything, so it takes the lock itself.
        let time = crate::timing::counter_low();
        let mut guard = KernelGuard::lock();
        RING.get(&mut guard.token).push(Record { time, event });
    }

    /// The CPU is going from one thread to another. Not called if it's staying where it is.
    #[cfg(CONFIG_MULTITHREADING)]
    pub(crate) fn on_switch(from: Option<ThreadId>, to: ThreadId) {
        if from != Some(to) {
            add(Event::ThreadSwitch {
                from: from.map(|id| id.0),
                to: to.0,
            });
        }
    }

    pub(crate) fn on_irq_enter(line: u32) {
        add(Event::IrqEnter { line });
    }

    pub(crate) fn on_irq_exit(line: u32) {
        add(Event::IrqExit { line });
    }

    /// Adds a marker of the application's own. Safe anywhere.
    pub fn event(id: u16, value: u32) {
        add(Event::User { id, value });
    }

    /// Takes out the oldest record there is.
    pub fn next() -> Option<Record> {
        let mut guard = KernelGuard::lock();
        RING.get(&mut guard.token).pop()
    }

    /// How many records have been lost since last cleared, for being overtaken by `CONFIG_TRACING_BUFFER_RECORDS`
    /// newer ones.
    pub fn lost() -> u32 {
        let mut guard = KernelGuard::lock();
        RING.get(&mut guard.token).lost()
    }

    /// Throws away everything, and the count of what's lost.
    pub fn clear() {
        let mut guard = KernelGuard::lock();
        RING.get(&mut guard.token).clear();
    }
}

#[cfg(CONFIG_TRACING_CTF)]
pub use ctf::*;

#[cfg(CONFIG_TRACING_CTF)]
// Without threads there are no semaphores or mutexes that block, and so nothing to trace in them.
#[cfg_attr(not(CONFIG_MULTITHREADING), allow(dead_code, unused_imports))]
mod ctf {
    use super::*;
    use crate::lock::KernelGuard;
    use crate::time::Timeout;
    use hermes_kcore::ctf::{self, Event};

    #[cfg(not(any(CONFIG_TRACING_BACKEND_UART, CONFIG_TRACING_BACKEND_RAM)))]
    compile_error!("TRACING_CTF needs a backend");

    #[cfg(CONFIG_TRACING_BACKEND_UART)]
    mod backend {
        use core::sync::atomic::{AtomicBool, Ordering};
        use hermes_drivers::serial::Uart;

        macro_rules! tracing_uart {
            (hermes_ns16550_pio, $node:ident) => {
                type Device = hermes_drivers::serial::ns16550_pio::Ns16550Pio;
            };
            (ns16550, $node:ident) => {
                type Device = hermes_drivers::serial::ns16550::Ns16550;
            };
            (arm_pl011, $node:ident) => {
                type Device = hermes_drivers::serial::pl011::Pl011;
            };
            (arm_cmsdk_uart, $node:ident) => {
                type Device = hermes_drivers::serial::cmsdk::Cmsdk;
            };
        }
        hermes_dt::dt_chosen_tracing_uart!(tracing_uart);

        static UART: Device = Device::new(hermes_dt::chosen::tracing_uart::REG_ADDR);
        static STARTED: AtomicBool = AtomicBool::new(false);

        /// With the kernel lock held, so one event's bytes are never mixed with another's.
        pub(super) fn output(bytes: &[u8]) {
            if !STARTED.swap(true, Ordering::Relaxed) {
                UART.init();
            }
            for &byte in bytes {
                UART.putc(byte);
            }
        }
    }

    #[cfg(CONFIG_TRACING_BACKEND_RAM)]
    mod backend {
        use crate::lock::{KCell, KernelGuard};
        use hermes_kcore::ctf::RamBuffer;

        const SIZE: usize = hermes_config::RAM_TRACING_BUFFER_SIZE as usize;

        static RAM: KCell<RamBuffer<SIZE>> = KCell::new(RamBuffer::new());

        pub(super) fn output(bytes: &[u8]) {
            let mut guard = KernelGuard::lock();
            RAM.get(&mut guard.token).output(bytes);
        }

        /// Where the trace is and how long it is so far, for a debugger or the test bench to read it out of
        /// memory, as Zephyr's `ram_tracing` is, and whether the buffer's turned anything away.
        pub fn ram_trace() -> (usize, usize, bool) {
            let mut guard = KernelGuard::lock();
            let ram = RAM.get(&mut guard.token);
            (ram.contents().as_ptr() as usize, ram.contents().len(), ram.is_full())
        }

        /// Starts the trace again, empty.
        pub fn ram_clear() {
            let mut guard = KernelGuard::lock();
            RAM.get(&mut guard.token).clear();
        }
    }

    #[cfg(CONFIG_TRACING_BACKEND_RAM)]
    pub use backend::{ram_clear, ram_trace};

    fn emit(event: Event) {
        // The whole of it with interrupts masked, the timestamp too, so that events are in time order.
        let _guard = KernelGuard::lock();
        let nanos = crate::time::cycles_to_nanos(crate::time::cycles());
        let mut bytes = [0; ctf::MAX_EVENT];
        let len = event.encode(nanos, &mut bytes);
        backend::output(&bytes[..len]);
    }

    /// Zephyr's `k_timeout_t` ticks, as its CTF hooks write them.
    pub(crate) fn timeout_field(timeout: Timeout) -> u32 {
        match timeout {
            Timeout::NoWait => 0,
            Timeout::Ticks(ticks) => ticks.min(u64::from(u32::MAX - 1)) as u32,
            Timeout::Forever => ctf::TIMEOUT_FOREVER,
        }
    }

    /// The CPU is going from one thread to another, called with their names. Not called if it's staying
    /// where it is.
    #[cfg(CONFIG_MULTITHREADING)]
    pub(crate) fn on_switch(from: Option<(ThreadId, &[u8])>, to: (ThreadId, &[u8])) {
        if let Some((from, name)) = from {
            if from == to.0 {
                return;
            }
            emit(Event::ThreadSwitchedOut {
                thread: u32::from(from.0),
                name,
            });
        }
        emit(Event::ThreadSwitchedIn {
            thread: u32::from(to.0.0),
            name: to.1,
        });
    }

    pub(crate) fn on_irq_enter(_line: u32) {
        emit(Event::IsrEnter);
    }

    pub(crate) fn on_irq_exit(_line: u32) {
        emit(Event::IsrExit);
    }

    /// An object's number in a trace: its address, as Zephyr's is.
    pub(crate) fn object<T>(object: &T) -> u32 {
        core::ptr::from_ref(object) as usize as u32
    }

    pub(crate) fn sem_give_enter(sem: u32) {
        emit(Event::SemaphoreGiveEnter { sem });
    }

    pub(crate) fn sem_give_exit(sem: u32) {
        emit(Event::SemaphoreGiveExit { sem });
    }

    pub(crate) fn sem_take_enter(sem: u32, timeout: Timeout) {
        emit(Event::SemaphoreTakeEnter {
            sem,
            timeout: timeout_field(timeout),
        });
    }

    pub(crate) fn sem_take_exit(sem: u32, timeout: Timeout, ret: i32) {
        emit(Event::SemaphoreTakeExit {
            sem,
            timeout: timeout_field(timeout),
            ret,
        });
    }

    pub(crate) fn mutex_lock_enter(mutex: u32, timeout: Timeout) {
        emit(Event::MutexLockEnter {
            mutex,
            timeout: timeout_field(timeout),
        });
    }

    pub(crate) fn mutex_lock_exit(mutex: u32, timeout: Timeout, ret: i32) {
        emit(Event::MutexLockExit {
            mutex,
            timeout: timeout_field(timeout),
            ret,
        });
    }

    pub(crate) fn mutex_unlock_enter(mutex: u32) {
        emit(Event::MutexUnlockEnter { mutex });
    }

    pub(crate) fn mutex_unlock_exit(mutex: u32, ret: i32) {
        emit(Event::MutexUnlockExit { mutex, ret });
    }

    /// Zephyr's `sys_trace_named_event`: a name of the application's, cut to 19 bytes, and two words.
    /// Safe anywhere.
    pub fn named_event(name: &str, arg0: u32, arg1: u32) {
        emit(Event::Named {
            name: name.as_bytes(),
            arg0,
            arg1,
        });
    }
}
