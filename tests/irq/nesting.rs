//! Nested interrupts, by what one line's handler sees of another's, which it raises itself: a more
//! urgent line gets in, and one of the same priority or less urgent waits for it to end. A line raised
//! again in its own handler waits too, so how deep handlers go is bounded by how many priorities there
//! are, and the interrupt stack is measured against that. A thread a nested handler wakes runs only once
//! the outermost has ended. Cortex-M's NVIC does all this by itself; elsewhere it's
//! `NESTED_INTERRUPTS`: see §7.63 of the design.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering::SeqCst};
use hermes::sync::Semaphore;
use hermes::time::Timeout;
use hermes::{irq, println, time};

/// Two lines that software can raise, with nothing else connected to them, and what makes each
/// pending, and quiet again from its handler.
#[cfg(CONFIG_INTC_PLIC)]
mod port {
    /// The mode's software interrupt, which `claim` clears.
    pub const A: u32 = hermes::irq::SOFT_LINE;
    /// QEMU's Goldfish RTC, a PLIC source, whose alarm set in the past raises it at once.
    pub const B: u32 = hermes_dt::labels::rtc0::IRQ;
    const RTC: usize = hermes_dt::labels::rtc0::REG_ADDR;
    const ALARM_LOW: usize = 0x08;
    const ALARM_HIGH: usize = 0x0c;
    const IRQ_ENABLED: usize = 0x10;
    const CLEAR_INTERRUPT: usize = 0x1c;
    /// The PLIC's priorities, and the mode's own interrupts at any of them.
    pub const LEVELS: usize = 7;

    fn rtc(offset: usize, value: u32) {
        // SAFETY: the RTC's registers, from the devicetree, whose driver isn't built.
        unsafe { ((RTC + offset) as *mut u32).write_volatile(value) };
    }

    pub fn raise(line: u32) {
        if line == A {
            hermes::irq::raise_soft();
        } else {
            rtc(IRQ_ENABLED, 1);
            rtc(ALARM_HIGH, 0);
            rtc(ALARM_LOW, 0);
        }
    }

    pub fn quiet(line: u32) {
        if line == B {
            rtc(IRQ_ENABLED, 0);
            rtc(CLEAR_INTERRUPT, 1);
        }
    }
}

/// Lines no device on these boards has, made pending through the NVIC's set-pending registers.
#[cfg(CONFIG_INTC_NVIC)]
mod port {
    pub const A: u32 = 29;
    pub const B: u32 = 30;
    const ISPR: *mut u32 = 0xe000_e200 as *mut u32;
    /// What the kernel's priorities come to on the NVIC: three bits, less what's above them.
    pub const LEVELS: usize = 7;

    pub fn raise(line: u32) {
        // SAFETY: only makes a line pending that has a handler connected; the barriers have it taken, if
        // it can be, before the next instruction.
        unsafe {
            ISPR.write_volatile(1 << line);
            core::arch::asm!("dsb", "isb", options(nostack, preserves_flags));
        }
    }

    pub fn quiet(_line: u32) {}
}

/// The soft line, and SGI 2, which nothing else uses, sent to this CPU alone. SGI 1 is between CPUs.
#[cfg(any(CONFIG_INTC_GICV2, CONFIG_INTC_GICV3))]
mod port {
    pub const A: u32 = hermes::irq::SOFT_LINE;
    pub const B: u32 = 2;
    /// What [`gic_priority`](hermes_drivers::intc) makes of the kernel's: 0 to 14, 16 apart.
    pub const LEVELS: usize = 15;

    #[cfg(CONFIG_INTC_GICV2)]
    fn send_to_self(sgi: u32) {
        // SAFETY: GICD_SGIR, with the filter that sends it to the CPU writing, and nothing else.
        unsafe { ((hermes_dt::labels::gic::REG_ADDR + 0xf00) as *mut u32).write_volatile(2 << 24 | sgi) };
    }

    #[cfg(all(CONFIG_INTC_GICV3, target_arch = "aarch64"))]
    fn send_to_self(sgi: u32) {
        use hermes::Arch;
        let targets = 1u64 << hermes::Cpu::cpu_id();
        // SAFETY: only generates an SGI, to this CPU, in its cluster of sixteen.
        unsafe { core::arch::asm!("msr ICC_SGI1R_EL1, {}", "isb", in(reg) u64::from(sgi) << 24 | targets) };
    }

    #[cfg(all(CONFIG_INTC_GICV3, target_arch = "arm"))]
    fn send_to_self(sgi: u32) {
        use hermes::Arch;
        let targets = 1u32 << hermes::Cpu::cpu_id();
        // SAFETY: ICC_SGI1R, 64 bits: only generates an SGI, to this CPU.
        unsafe { core::arch::asm!("mcrr p15, 0, {}, {}, c12", "isb", in(reg) sgi << 24 | targets, in(reg) 0u32) };
    }

    pub fn raise(line: u32) {
        if line == A {
            hermes::irq::raise_soft();
        } else {
            send_to_self(line);
            // SAFETY: only orders the write above, so that the interrupt arrives no later than the next
            // instruction able to take it.
            unsafe { core::arch::asm!("dsb sy", "isb", options(nostack)) };
        }
    }

    pub fn quiet(_line: u32) {}
}

/// Priorities that are apart on every controller, and both less urgent than the timer's 0. Armv6-M has
/// only 0 to 2.
const URGENT: u8 = 1;
const LESS_URGENT: u8 = 2;

static OUTER_LINE: AtomicU32 = AtomicU32::new(0);
static INNER_LINE: AtomicU32 = AtomicU32::new(0);
static INNER_RAN: AtomicU32 = AtomicU32::new(0);
static OUTER_RAN: AtomicU32 = AtomicU32::new(0);
/// How many times the inner handler had run by the time the outer one ended.
static SEEN_INSIDE: AtomicU32 = AtomicU32::new(u32::MAX);
/// How deep in these handlers, and the most it's been.
static DEPTH: AtomicU32 = AtomicU32::new(0);
static MOST_DEPTH: AtomicU32 = AtomicU32::new(0);
/// The stack pointer at each depth, as the handler at it saw.
static SP: [AtomicUsize; 3] = [const { AtomicUsize::new(0) }; 3];
/// For the outer handler raising its own line: how many more times.
static AGAIN: AtomicU32 = AtomicU32::new(0);

fn irq_stack_top() -> usize {
    unsafe extern "C" {
        static __irq_stack_top: u8;
    }
    // SAFETY: only its address is taken, which the linker script gives.
    unsafe { &raw const __irq_stack_top as usize }
}

fn stack_pointer() -> usize {
    let here = 0u8;
    core::hint::black_box(&here) as *const u8 as usize
}

fn enter() {
    let depth = DEPTH.load(SeqCst) + 1;
    DEPTH.store(depth, SeqCst);
    if depth > MOST_DEPTH.load(SeqCst) {
        MOST_DEPTH.store(depth, SeqCst);
    }
    if let Some(slot) = SP.get(depth as usize) {
        slot.store(stack_pointer(), SeqCst);
    }
}

fn leave() {
    DEPTH.store(DEPTH.load(SeqCst) - 1, SeqCst);
}

/// Long enough for a pending interrupt to be taken many times over, if it can be.
fn linger() {
    time::busy_wait_us(500);
}

fn outer() {
    enter();
    port::quiet(OUTER_LINE.load(SeqCst));
    let before = INNER_RAN.load(SeqCst);
    port::raise(INNER_LINE.load(SeqCst));
    linger();
    SEEN_INSIDE.store(INNER_RAN.load(SeqCst) - before, SeqCst);
    OUTER_RAN.store(OUTER_RAN.load(SeqCst) + 1, SeqCst);
    leave();
}

fn inner() {
    enter();
    port::quiet(INNER_LINE.load(SeqCst));
    INNER_RAN.store(INNER_RAN.load(SeqCst) + 1, SeqCst);
    leave();
}

/// With several CPUs, all of this is on the first, which has the PLIC's sources and the timer, so that
/// one handler is inside another rather than beside it, and a thread that's woken waits for this one.
fn on_the_first_cpu() {
    #[cfg(CONFIG_SCHED_CPU_MASK)]
    hermes::thread::set_current_cpu_mask(1);
}

fn reset() {
    on_the_first_cpu();
    INNER_RAN.store(0, SeqCst);
    OUTER_RAN.store(0, SeqCst);
    SEEN_INSIDE.store(u32::MAX, SeqCst);
    DEPTH.store(0, SeqCst);
    MOST_DEPTH.store(0, SeqCst);
    for slot in &SP {
        slot.store(0, SeqCst);
    }
}

fn wait_for(counter: &AtomicU32, value: u32, what: &str) {
    let deadline = time::now() + time::millis_to_ticks(5_000);
    while counter.load(SeqCst) < value {
        assert!(time::now() < deadline, "{what} never ran");
    }
}

/// The outer line's handler raises the inner line, and says how many times that had run by its end.
fn one_inside_another(outer_line: u32, outer_priority: u8, inner_line: u32, inner_priority: u8) -> u32 {
    reset();
    OUTER_LINE.store(outer_line, SeqCst);
    INNER_LINE.store(inner_line, SeqCst);
    irq::connect(outer_line, outer_priority, outer).unwrap();
    irq::connect(inner_line, inner_priority, inner).unwrap();
    port::raise(outer_line);
    wait_for(&OUTER_RAN, 1, "the outer handler");
    // Either way it runs, inside or after.
    wait_for(&INNER_RAN, 1, "the inner handler");
    irq::disconnect(outer_line);
    irq::disconnect(inner_line);
    assert_eq!(DEPTH.load(SeqCst), 0);
    SEEN_INSIDE.load(SeqCst)
}

fn nests() -> bool {
    hermes_config::CPU_CORTEX_M || hermes_config::NESTED_INTERRUPTS
}

/// Raises its own line again, as long as there's `AGAIN`.
fn again() {
    enter();
    port::quiet(port::A);
    let left = AGAIN.load(SeqCst);
    if left > 0 {
        AGAIN.store(left - 1, SeqCst);
        port::raise(port::A);
        linger();
    }
    OUTER_RAN.store(OUTER_RAN.load(SeqCst) + 1, SeqCst);
    leave();
}

static WAKE: Semaphore = Semaphore::new(0, 1);
static WOKEN: AtomicBool = AtomicBool::new(false);
/// Whether the woken thread had run by the time the outer handler ended.
static WOKEN_INSIDE: AtomicBool = AtomicBool::new(true);

fn waker() {
    WAKE.take(Timeout::Forever).unwrap();
    WOKEN.store(true, SeqCst);
}

hermes::thread!(WAKER, stack = 2048, priority = 1, waker);

fn outer_then_look() {
    port::quiet(OUTER_LINE.load(SeqCst));
    port::raise(INNER_LINE.load(SeqCst));
    linger();
    WOKEN_INSIDE.store(WOKEN.load(SeqCst), SeqCst);
    OUTER_RAN.store(1, SeqCst);
}

fn inner_gives() {
    port::quiet(INNER_LINE.load(SeqCst));
    WAKE.give();
    INNER_RAN.store(INNER_RAN.load(SeqCst) + 1, SeqCst);
}

hermes::ktest! {
    fn a_more_urgent_line_gets_into_a_handler() {
        let first = one_inside_another(port::A, LESS_URGENT, port::B, URGENT);
        let second = one_inside_another(port::B, LESS_URGENT, port::A, URGENT);
        println!("the more urgent line got in: {first}, {second}");
        let expected = if nests() { 1 } else { 0 };
        assert_eq!((first, second), (expected, expected));
        if nests() {
            assert_eq!(MOST_DEPTH.load(SeqCst), 2);
        }
    }

    fn a_less_urgent_line_waits() {
        assert_eq!(one_inside_another(port::A, URGENT, port::B, LESS_URGENT), 0);
        assert_eq!(one_inside_another(port::B, URGENT, port::A, LESS_URGENT), 0);
        assert_eq!(MOST_DEPTH.load(SeqCst), 1);
    }

    fn a_line_of_the_same_priority_waits() {
        assert_eq!(one_inside_another(port::A, LESS_URGENT, port::B, LESS_URGENT), 0);
        assert_eq!(one_inside_another(port::B, URGENT, port::A, URGENT), 0);
        assert_eq!(MOST_DEPTH.load(SeqCst), 1);
    }

    // So handlers go only as deep as there are priorities, and each goes back to the same stack.
    fn a_line_raised_in_its_own_handler_waits_for_it() {
        reset();
        AGAIN.store(5, SeqCst);
        irq::connect(port::A, LESS_URGENT, again).unwrap();
        port::raise(port::A);
        wait_for(&OUTER_RAN, 6, "the handler");
        irq::disconnect(port::A);
        assert_eq!(MOST_DEPTH.load(SeqCst), 1);
    }

    // Each level takes a trap frame and the handler's own frames from the interrupt stack, and there can
    // be one at every priority. What one costs here, times how many priorities there are, has to fit.
    fn the_interrupt_stack_holds_a_handler_at_every_priority() {
        if !nests() {
            return;
        }
        one_inside_another(port::A, LESS_URGENT, port::B, URGENT);
        let (outer_sp, inner_sp) = (SP[1].load(SeqCst), SP[2].load(SeqCst));
        assert!(inner_sp != 0 && inner_sp < outer_sp, "the inner handler wasn't deeper: {inner_sp:#x}, {outer_sp:#x}");
        let level = outer_sp - inner_sp;
        let size = hermes_config::ISR_STACK_SIZE as usize;
        // With one CPU, what the outermost handler has under it already, from the top of the stack.
        let first = if hermes_config::SMP { level } else { irq_stack_top() - outer_sp };
        println!("a level of nesting takes {level} bytes, and the first {first}, of {size}: there can be {}", port::LEVELS);
        assert!(
            first + level * (port::LEVELS - 1) < size,
            "{} levels of {level} bytes, after {first}, don't fit in {size}",
            port::LEVELS
        );
    }

    // The nested handler makes a more urgent thread ready, and it runs only once the outermost has ended.
    fn a_thread_a_nested_handler_wakes_waits_for_the_outermost() {
        reset();
        WOKEN.store(false, SeqCst);
        WOKEN_INSIDE.store(true, SeqCst);
        #[cfg(CONFIG_SCHED_CPU_MASK)]
        WAKER.set_cpu_mask(1);
        WAKER.start();
        // It's more urgent than this, so it's waiting on the semaphore by now.
        OUTER_LINE.store(port::A, SeqCst);
        INNER_LINE.store(port::B, SeqCst);
        irq::connect(port::A, LESS_URGENT, outer_then_look).unwrap();
        irq::connect(port::B, URGENT, inner_gives).unwrap();
        port::raise(port::A);
        wait_for(&OUTER_RAN, 1, "the outer handler");
        wait_for(&INNER_RAN, 1, "the inner handler");
        irq::disconnect(port::A);
        irq::disconnect(port::B);
        assert!(WOKEN.load(SeqCst), "the thread didn't run before this, which it's more urgent than");
        assert!(!WOKEN_INSIDE.load(SeqCst), "the thread ran while the outer handler hadn't ended");
    }
}

hermes::ktest_main!("nesting");
