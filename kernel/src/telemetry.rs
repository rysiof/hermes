//! Telemetry: statistics from `stats_group!` and the kernel's own, and a service to read them.
//!
//! The service is named `telemetry`, and its wire format is in `kcore::telemetry`. It's a function
//! that runs on the caller's thread, so asking costs only the caller. User mode gets at it through
//! `hermes_user::ipc_call`, and kernel code by [`read_entries`], with or without user mode.
//!
//! Statistics are read one at a time, not all at once: see `kcore::telemetry`.

use crate::irq;
use crate::stats::Group;
use core::fmt::Write;
use core::sync::atomic::{AtomicU32, Ordering};
use hermes_kcore::log::text::FixedText;
pub use hermes_kcore::telemetry::Kind;
use hermes_kcore::telemetry::NAME_MAX;

const LINES: usize = hermes_config::NUM_IRQS as usize;

static IRQ_COUNTS: [AtomicU32; LINES] = [const { AtomicU32::new(0) }; LINES];

/// An interrupt arrived on `line`. Runs for every interrupt, so it has to be this cheap.
pub(crate) fn on_irq(line: u32) {
    if let Some(count) = IRQ_COUNTS.get(line as usize) {
        count.fetch_add(1, Ordering::Relaxed);
    }
}

#[cfg(CONFIG_MULTITHREADING)]
mod scheduling {
    use super::*;
    use hermes_drivers::timer::{SysTimer, Timer};
    use hermes_kcore::ThreadId;

    const THREADS: usize = hermes_config::MAX_THREADS as usize;

    pub(super) static SWITCHES: AtomicU32 = AtomicU32::new(0);
    pub(super) static CPU_TICKS: [AtomicU32; THREADS] = [const { AtomicU32::new(0) }; THREADS];
    static LAST_SWITCH: AtomicU32 = AtomicU32::new(0);

    /// The CPU is going from one thread to another, with the lock held. Time's counted in ticks of
    /// the system clock, so a thread that only runs between ticks is seen as using none.
    pub(crate) fn on_switch(from: Option<ThreadId>, to: ThreadId) {
        if from == Some(to) {
            return;
        }
        SWITCHES.fetch_add(1, Ordering::Relaxed);
        let now = SysTimer::now() as u32;
        let last = LAST_SWITCH.swap(now, Ordering::Relaxed);
        if let Some(from) = from {
            CPU_TICKS[from.index()].fetch_add(now.wrapping_sub(last), Ordering::Relaxed);
        }
    }

    /// How many context switches there have been since boot.
    pub fn context_switches() -> u32 {
        SWITCHES.load(Ordering::Relaxed)
    }

    /// How many ticks a thread slot's threads have used, up to their last switch away.
    pub fn thread_cpu_ticks(thread: ThreadId) -> u32 {
        CPU_TICKS.get(thread.index()).map_or(0, |t| t.load(Ordering::Relaxed))
    }
}

#[cfg(CONFIG_MULTITHREADING)]
pub(crate) use scheduling::on_switch;
#[cfg(CONFIG_MULTITHREADING)]
pub use scheduling::{context_switches, thread_cpu_ticks};

/// How many interrupts have arrived on a line since boot.
pub fn irq_count(line: u32) -> u32 {
    IRQ_COUNTS.get(line as usize).map_or(0, |c| c.load(Ordering::Relaxed))
}

// Named so that a host linker, with no script of ours, provides these bounds itself.
unsafe extern "C" {
    static __start_hermes_stats_groups: u8;
    static __stop_hermes_stats_groups: u8;
}

/// A host link only defines a section's bounds if the section exists, so there's always this
/// group, with nothing in it.
#[used]
#[unsafe(link_section = "hermes_stats_groups")]
static SENTINEL: Group = Group { name: "", stats: &[] };

fn groups() -> &'static [Group] {
    // SAFETY: the linker brackets the section, which holds only the groups from `stats_group!`
    // and above.
    unsafe {
        let start = (&raw const __start_hermes_stats_groups).cast::<Group>();
        let end = (&raw const __stop_hermes_stats_groups).cast::<Group>();
        core::slice::from_raw_parts(start, end.offset_from(start) as usize)
    }
}

/// A statistic and its value now.
pub struct Reading {
    pub kind: Kind,
    pub name: FixedText<NAME_MAX>,
    pub value: u64,
}

fn reading(kind: Kind, value: u64, name: core::fmt::Arguments<'_>) -> Reading {
    let mut text = FixedText::new();
    let _ = text.write_fmt(name);
    Reading {
        kind,
        name: text,
        value,
    }
}

/// The kernel's own statistics that always exist, by number, and how many there are.
fn builtin(index: usize) -> Option<Reading> {
    let mut i = index;
    let mut next = |make: &dyn Fn() -> Reading| -> Option<Reading> {
        if i == 0 {
            return Some(make());
        }
        i -= 1;
        None
    };
    if let Some(r) = next(&|| {
        reading(
            Kind::Gauge,
            crate::time::uptime_millis(),
            format_args!("kernel.uptime_ms"),
        )
    }) {
        return Some(r);
    }
    #[cfg(CONFIG_MULTITHREADING)]
    if let Some(r) = next(&|| {
        reading(
            Kind::Counter,
            u64::from(context_switches()),
            format_args!("kernel.context_switches"),
        )
    }) {
        return Some(r);
    }
    #[cfg(CONFIG_LOG)]
    if let Some(r) = next(&|| {
        reading(
            Kind::Counter,
            crate::log::stats().dropped,
            format_args!("kernel.log_dropped"),
        )
    }) {
        return Some(r);
    }
    #[cfg(CONFIG_LOG)]
    if let Some(r) = next(&|| {
        reading(
            Kind::Counter,
            crate::log::stats().written,
            format_args!("kernel.log_written"),
        )
    }) {
        return Some(r);
    }
    #[cfg(all(CONFIG_LOG, CONFIG_USERSPACE))]
    if let Some(r) = next(&|| {
        reading(
            Kind::Counter,
            crate::log::stats().user_limited,
            format_args!("kernel.log_user_limited"),
        )
    }) {
        return Some(r);
    }
    #[cfg(CONFIG_HEAP)]
    {
        let names: [(&str, fn(&crate::mem::HeapStats) -> usize, Kind); 6] = [
            ("heap.capacity", |s| s.capacity, Kind::Gauge),
            ("heap.free_bytes", |s| s.free_bytes, Kind::Gauge),
            ("heap.allocated_bytes", |s| s.allocated_bytes, Kind::Gauge),
            ("heap.peak_allocated_bytes", |s| s.peak_allocated_bytes, Kind::Gauge),
            ("heap.allocations", |s| s.allocations, Kind::Gauge),
            ("heap.largest_free", |s| s.largest_free, Kind::Gauge),
        ];
        for (name, read, kind) in names {
            if let Some(r) = next(&|| reading(kind, read(&crate::mem::stats()) as u64, format_args!("{}", name))) {
                return Some(r);
            }
        }
    }
    let _ = &mut next;
    None
}

/// Calls `visit` for each statistic from number `from` on, until it returns false. The kernel's
/// come first, then each line and thread that's seen any activity, then those from `stats_group!`.
/// A line or thread that wakes up shifts those after it along, which is why a client can see one
/// twice. Returns how many there are in all.
pub fn read_entries(from: usize, mut visit: impl FnMut(&Reading) -> bool) -> usize {
    let mut index = 0;
    let mut wanted = true;
    let mut offer = |make: &dyn Fn() -> Reading| {
        if wanted && index >= from {
            wanted = visit(&make());
        }
        index += 1;
    };
    let mut builtin_index = 0;
    while builtin(builtin_index).is_some() {
        let at = builtin_index;
        offer(&|| builtin(at).expect("it was there a moment ago"));
        builtin_index += 1;
    }
    for line in 0..LINES as u32 {
        let count = irq_count(line);
        if count != 0 {
            offer(&|| reading(Kind::Counter, u64::from(count), format_args!("irq.line{}", line)));
        }
    }
    #[cfg(CONFIG_MULTITHREADING)]
    for thread in 0..hermes_config::MAX_THREADS as u16 {
        let ticks = thread_cpu_ticks(hermes_kcore::ThreadId(thread));
        if ticks != 0 {
            offer(&|| reading(Kind::Counter, u64::from(ticks), format_args!("thread.{}.cpu_ticks", thread)));
        }
    }
    for group in groups() {
        for stat in group.stats {
            offer(&|| {
                reading(
                    stat.kind,
                    u64::from(stat.stat.get()),
                    format_args!("{}.{}", group.name, stat.name),
                )
            });
        }
    }
    index
}

/// The value of a statistic right now, by its full name.
pub fn read(name: &str) -> Option<u64> {
    let mut found = None;
    read_entries(0, |reading| {
        if reading.name.as_bytes() == name.as_bytes() {
            found = Some(reading.value);
            false
        } else {
            true
        }
    });
    found
}

#[cfg(CONFIG_USERSPACE)]
mod service {
    use super::*;
    use hermes_abi::Error;
    use hermes_kcore::telemetry::{END, ENTRY_MAX, HEADER_LEN, OP_GET, OP_READ, ReplyWriter, Request, parse_request};

    /// The most a request can be, and the most a reply is built up to at a time.
    const MAX_REQUEST: usize = 64;
    const MAX_REPLY: usize = 512;

    /// What the service does with a request that's been copied in.
    fn answer(request: &[u8], reply: &mut [u8]) -> Result<usize, Error> {
        match parse_request(request).map_err(|_| Error::Invalid)? {
            Request::Read { cursor } => {
                let mut writer = ReplyWriter::new(reply, OP_READ).ok_or(Error::TooBig)?;
                let mut next = END;
                let cursor = cursor as usize;
                let mut at = cursor;
                let total = read_entries(cursor, |reading| {
                    let name = core::str::from_utf8(reading.name.as_bytes()).unwrap_or("?");
                    if writer.entry(reading.kind, name, reading.value) {
                        at += 1;
                        true
                    } else {
                        next = at.min(END as usize - 1) as u16;
                        false
                    }
                });
                // Not even one entry fitting means the caller's buffer can never get anywhere.
                if writer.count() == 0 && next != END {
                    return Err(Error::TooBig);
                }
                Ok(writer.finish(total.min(END as usize - 1) as u16, next))
            }
            Request::Get { name } => {
                let mut writer = ReplyWriter::new(reply, OP_GET).ok_or(Error::TooBig)?;
                let mut found = false;
                let mut fitted = true;
                read_entries(0, |reading| {
                    if reading.name.as_bytes() == name.as_bytes() {
                        found = true;
                        fitted = writer.entry(reading.kind, name, reading.value);
                        false
                    } else {
                        true
                    }
                });
                if !found {
                    return Err(Error::NotFound);
                }
                if !fitted {
                    return Err(Error::TooBig);
                }
                Ok(writer.finish(1, END))
            }
        }
    }

    /// What `ipc` calls. The kernel has checked the caller may use both buffers, and the caller
    /// is blocked on this very function, though another of its domain's threads may still write
    /// to the request as it's read, which is why it's only read once.
    extern "C" fn serve(
        _arg: usize,
        request: *const u8,
        request_len: usize,
        reply: *mut u8,
        reply_capacity: usize,
    ) -> usize {
        if request_len > MAX_REQUEST {
            return Error::Invalid.to_wire();
        }
        let mut copy = [0; MAX_REQUEST];
        for (i, byte) in copy[..request_len].iter_mut().enumerate() {
            // SAFETY: checked by `ipc` as readable by the caller, and within the length given.
            *byte = unsafe { request.add(i).read_volatile() };
        }
        let mut built = [0; MAX_REPLY];
        let room = reply_capacity.min(MAX_REPLY);
        match answer(&copy[..request_len], &mut built[..room]) {
            Ok(len) => {
                // SAFETY: checked by `ipc` as writable by the caller, and `len` fits, as the reply
                // was built in no more than the caller's capacity.
                unsafe { core::ptr::copy(built.as_ptr(), reply, len) };
                len
            }
            Err(error) => error.to_wire(),
        }
    }

    // A reply has to be able to hold at least one entry of any name.
    const _: () = assert!(MAX_REPLY >= HEADER_LEN + ENTRY_MAX);

    pub(super) fn register() {
        crate::ipc::register_function(b"telemetry", serve, 0).expect("nothing can have taken the name during boot");
    }
}

#[cfg(all(CONFIG_LOG, CONFIG_WORKQUEUE))]
mod snapshot {
    use super::*;
    use crate::workq::DelayableWork;

    crate::log_module!(telemetry, Info);

    static PERIOD_MS: AtomicU32 = AtomicU32::new(hermes_config::TELEMETRY_SNAPSHOT_PERIOD_MS);
    static WORK: DelayableWork = DelayableWork::new(run);

    fn run() {
        write_snapshot();
        let period = PERIOD_MS.load(Ordering::Relaxed);
        if period != 0 {
            WORK.schedule(u64::from(period));
        }
    }

    /// Logs every statistic now, one message each, at the info level.
    pub fn write_snapshot() {
        read_entries(0, |reading| {
            let name = core::str::from_utf8(reading.name.as_bytes()).unwrap_or("?");
            crate::log_info!("{}={}", name, reading.value);
            true
        });
    }

    /// Changes how often statistics are logged, starting now. 0 stops it.
    pub fn set_snapshot_period(ms: u32) {
        PERIOD_MS.store(ms, Ordering::Relaxed);
        if ms != 0 {
            WORK.schedule(u64::from(ms));
        } else {
            WORK.cancel();
        }
    }

    pub(super) fn start() {
        let period = PERIOD_MS.load(Ordering::Relaxed);
        if period != 0 {
            WORK.schedule(u64::from(period));
        }
    }
}

#[cfg(all(CONFIG_LOG, CONFIG_WORKQUEUE))]
pub use snapshot::{set_snapshot_period, write_snapshot};

pub(crate) fn init() {
    #[cfg(CONFIG_USERSPACE)]
    service::register();
    #[cfg(all(CONFIG_LOG, CONFIG_WORKQUEUE))]
    snapshot::start();
    let _ = irq::in_isr();
}
