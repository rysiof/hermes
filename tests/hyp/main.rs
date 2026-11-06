//! The kernel as a hypervisor of two guests in VS-mode: each in memory of its own by the G-stage, with
//! interrupts sent to one and not the other, timers of their own, and a critical guest's deadlines met
//! beside one that never stops. See section 7.48 of docs/DESIGN.md.
//!
//! Both guests are the same small program, below, copied into each one's memory: neither runs code
//! the other can reach, nor the host's. It's position-independent, takes what to do in a0, and talks to
//! the hypervisor by `ecall`.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use hermes::hyp::{Error, Exit, Lines, Perm, Region, Tables, Vcpu, Vm};
use hermes_kcore::riscv_gstage::{Access, GuestPageFault};

core::arch::global_asm!(
    r#"
    # Not executable in the host: it's only ever run where it's been copied to, in a guest.
    .section .rodata.hyp_guest, "a"
    .balign 4
    .global hyp_guest_start
hyp_guest_start:
    li sp, {stack}
    li s0, {data}
    lla t0, 90f
    csrw stvec, t0
    # Software, timer and external, each as the guest's supervisor mode sees them.
    li t0, 0x222
    csrw sie, t0
    csrsi sstatus, 2
    li t0, 0
    beq a0, t0, 10f
    li t0, 1
    beq a0, t0, 11f
    li t0, 2
    beq a0, t0, 12f
    li t0, 3
    beq a0, t0, 13f
    li t0, 4
    beq a0, t0, 14f
    li t0, 5
    beq a0, t0, 15f
    li t0, 6
    beq a0, t0, 16f
    li t0, 7
    beq a0, t0, 18f
    j 80f

    # 0: load from a1, and report what was there.
10: ld a0, 0(a1)
    li a7, {report}
    ecall
    j 81f
    # 1: store a2 at a1.
11: sd a2, 0(a1)
    j 80f
    # 2: jump to a1.
12: jr a1
    # 3: wait, by wfi, for a1 software interrupts.
13: ld t0, 0(s0)
    bgeu t0, a1, 80f
    wfi
    j 13b
    # 4: spin a1 times, taking whatever interrupts come.
14: addi a1, a1, -1
    bnez a1, 14b
    j 80f
    # 5: a1 periods of a2 ticks, each by the timer, waiting in between.
15: rdtime t0
    li s1, 0
1:  addi s1, s1, 1
    add t0, t0, a2
    sd t0, 40(s0)
    csrw {stimecmp}, t0
2:  ld t1, 8(s0)
    bgeu t1, s1, 3f
    wfi
    j 2b
3:  bltu s1, a1, 1b
    j 80f
    # 6: count, at data + 32, for ever.
16: ld t0, 32(s0)
    addi t0, t0, 1
    sd t0, 32(s0)
    j 16b
    # 7: with interrupts masked, yield; then let the timer, a2 ahead, come due, and yield again; then
    # take whatever's pending.
18: csrci sstatus, 2
    li a7, {yield_}
    ecall
    rdtime t0
    add t0, t0, a2
    sd t0, 40(s0)
    csrw {stimecmp}, t0
1:  rdtime t1
    bltu t1, t0, 1b
    li a7, {yield_}
    ecall
    csrsi sstatus, 2
    nop
    j 80f

    # Reports the counts of software, timer and external interrupts, and the timer's worst lateness.
80: ld a0, 0(s0)
    ld a1, 8(s0)
    ld a2, 16(s0)
    ld a3, 24(s0)
    li a7, {report}
    ecall
81: li a7, {done}
    ecall
    j 81b

    .balign 4
90: addi sp, sp, -48
    sd t0, 0(sp)
    sd t1, 8(sp)
    sd t2, 16(sp)
    sd a0, 24(sp)
    sd a7, 32(sp)
    csrr t0, scause
    slli t0, t0, 1
    srli t0, t0, 1
    li t1, 1
    beq t0, t1, 91f
    li t1, 5
    beq t0, t1, 92f
    li t1, 9
    beq t0, t1, 93f
    # An exception: the hypervisor hears of it.
    mv a0, t0
    csrr a1, sepc
    li a7, {fault}
    ecall
91: csrci sip, 2
    ld t1, 0(s0)
    addi t1, t1, 1
    sd t1, 0(s0)
    j 99f
92: rdtime t1
    ld t2, 40(s0)
    sub t1, t1, t2
    ld t2, 24(s0)
    bgeu t2, t1, 1f
    sd t1, 24(s0)
1:  li t1, -1
    csrw {stimecmp}, t1
    ld t1, 8(s0)
    addi t1, t1, 1
    sd t1, 8(s0)
    j 99f
93: li a7, {eoi}
    ecall
    ld t1, 16(s0)
    addi t1, t1, 1
    sd t1, 16(s0)
99: ld t0, 0(sp)
    ld t1, 8(sp)
    ld t2, 16(sp)
    ld a0, 24(sp)
    ld a7, 32(sp)
    addi sp, sp, 48
    sret
    .global hyp_guest_end
hyp_guest_end:
    "#,
    stack = const GPA_DATA + PAGE,
    data = const GPA_DATA,
    stimecmp = const 0x14d,
    report = const REPORT,
    done = const DONE,
    yield_ = const YIELD,
    fault = const FAULT,
    eoi = const EOI,
);

unsafe extern "C" {
    static hyp_guest_start: u8;
    static hyp_guest_end: u8;
}

const PAGE: u64 = 4096;
/// Each guest's memory, as it sees it: a page of code, one of data and stack, and one it can only read.
const GPA_CODE: u64 = 0x8000_0000;
const GPA_DATA: u64 = GPA_CODE + PAGE;
const GPA_READ_ONLY: u64 = GPA_DATA + PAGE;
const SIZE: usize = 3 * PAGE as usize;

/// The guest's hypercalls, by a7.
const DONE: usize = 0;
const REPORT: usize = 2;
const YIELD: usize = 3;
const EOI: usize = 4;
const FAULT: usize = 5;

/// What the guest does, by a0.
const LOAD: usize = 0;
const STORE: usize = 1;
const JUMP: usize = 2;
const WAIT_SOFTWARE: usize = 3;
const SPIN: usize = 4;
const PERIODIC: usize = 5;
const COUNT_FOR_EVER: usize = 6;
const MASKED_YIELD: usize = 7;

#[repr(C, align(4096))]
struct Memory([u8; SIZE]);

static mut MEMORY_A: Memory = Memory([0; SIZE]);
static mut MEMORY_B: Memory = Memory([0; SIZE]);
static mut TABLES_A: Tables = Tables::new();
static mut TABLES_B: Tables = Tables::new();
static LINES_A: Lines = Lines::new();
static LINES_B: Lines = Lines::new();

fn host(memory: *mut Memory) -> u64 {
    memory as u64
}

/// A guest's memory, cleared, with the program in its first page.
fn load(memory: *mut Memory) {
    // SAFETY: the program's bytes are between the two symbols, which are in one section.
    let program = unsafe {
        let start = &raw const hyp_guest_start;
        core::slice::from_raw_parts(start, (&raw const hyp_guest_end).offset_from(start) as usize)
    };
    assert!(program.len() <= PAGE as usize);
    // SAFETY: only these tests use the guests' memory, one at a time, and no guest is running.
    unsafe {
        let memory = &mut (*memory).0;
        memory.fill(0);
        memory[..program.len()].copy_from_slice(program);
    }
}

fn regions(memory: *mut Memory) -> [Region; 3] {
    let base = host(memory);
    [
        Region {
            gpa: GPA_CODE,
            host: base,
            size: PAGE,
            perm: Perm::RX,
        },
        Region {
            gpa: GPA_DATA,
            host: base + PAGE,
            size: PAGE,
            perm: Perm::RW,
        },
        Region {
            gpa: GPA_READ_ONLY,
            host: base + 2 * PAGE,
            size: PAGE,
            perm: Perm::R,
        },
    ]
}

fn vm_a() -> Vm {
    load(&raw mut MEMORY_A);
    // SAFETY: one VM at a time has these tables, and it's dropped before the next test.
    Vm::new(1, unsafe { &mut *&raw mut TABLES_A }, &regions(&raw mut MEMORY_A)).unwrap()
}

fn vm_b() -> Vm {
    load(&raw mut MEMORY_B);
    // SAFETY: as vm_a.
    Vm::new(2, unsafe { &mut *&raw mut TABLES_B }, &regions(&raw mut MEMORY_B)).unwrap()
}

/// A word of a guest's data page, as the host sees it.
fn data_word(memory: *mut Memory, index: usize) -> u64 {
    // SAFETY: inside the data page; the guest isn't running, or only ever writes whole words.
    unsafe { ((host(memory) + PAGE) as *const u64).add(index).read_volatile() }
}

/// Runs a guest until it's done, answering its hypercalls, and returns what it last reported.
fn run_to_end(vcpu: &mut Vcpu, lines: &'static Lines) -> [usize; 4] {
    let mut report = [usize::MAX; 4];
    loop {
        match vcpu.run() {
            Exit::Hypercall { function: DONE, .. } => return report,
            Exit::Hypercall { function: REPORT, args } => report = args,
            Exit::Hypercall { function: YIELD, .. } => {}
            Exit::Hypercall { function: EOI, .. } => lines.lower_external(),
            other => panic!("the guest stopped for {:?} at {:#x}", other, vcpu.pc()),
        }
    }
}

hermes::ktest! {
    fn a_guest_runs_and_reads_its_own_memory() {
        let vm = vm_a();
        let mut vcpu = Vcpu::new(&vm, &LINES_A, GPA_CODE, [LOAD, GPA_CODE as usize, 0]);
        let first = u32::from_le_bytes(unsafe { (*(&raw const MEMORY_A)).0 }[..4].try_into().unwrap());
        let report = run_to_end(&mut vcpu, &LINES_A);
        assert_eq!(report[0] as u32, first);
    }

    fn a_guest_writes_its_own_data() {
        let vm = vm_a();
        let mut vcpu = Vcpu::new(&vm, &LINES_A, GPA_CODE, [STORE, (GPA_DATA + 64) as usize, 0x5eed]);
        run_to_end(&mut vcpu, &LINES_A);
        assert_eq!(data_word(&raw mut MEMORY_A, 8), 0x5eed);
    }

    // The isolation itself: A, given where B's bytes are in the host, can't reach them by any access,
    // and the hypervisor hears of each attempt as a guest-page fault at that address.
    fn a_guest_touching_the_others_memory_faults_to_the_hypervisor() {
        let vm_b = vm_b();
        let vm_a = vm_a();
        let b_data = host(&raw mut MEMORY_B) + PAGE;
        // SAFETY: B isn't running.
        unsafe { (b_data as *mut u64).write_volatile(0xb0b) };
        for (what, access) in [(LOAD, Access::Load), (STORE, Access::Store), (JUMP, Access::Fetch)] {
            let mut vcpu = Vcpu::new(&vm_a, &LINES_A, GPA_CODE, [what, b_data as usize, 0xa]);
            match vcpu.run() {
                Exit::GuestPageFault { fault, .. } => assert_eq!(fault, GuestPageFault { gpa: b_data, access }),
                other => panic!("A's {:?} of B's memory was {:?}", access, other),
            }
        }
        assert_eq!(unsafe { (b_data as *const u64).read_volatile() }, 0xb0b);
        // And B, which has it, reads what it is.
        let mut vcpu = Vcpu::new(&vm_b, &LINES_B, GPA_CODE, [LOAD, GPA_DATA as usize, 0]);
        assert_eq!(run_to_end(&mut vcpu, &LINES_B)[0], 0xb0b);
    }

    fn the_g_stage_holds_a_guest_to_each_pages_permissions() {
        let vm = vm_a();
        let cases = [
            (STORE, GPA_CODE + 8, Access::Store),
            (STORE, GPA_READ_ONLY, Access::Store),
            (JUMP, GPA_DATA, Access::Fetch),
            (JUMP, GPA_READ_ONLY, Access::Fetch),
            (LOAD, GPA_READ_ONLY + PAGE, Access::Load),
        ];
        for (what, gpa, access) in cases {
            let mut vcpu = Vcpu::new(&vm, &LINES_A, GPA_CODE, [what, gpa as usize, 1]);
            match vcpu.run() {
                Exit::GuestPageFault { fault, .. } => assert_eq!(fault, GuestPageFault { gpa, access }),
                other => panic!("{:?} at {:#x} was {:?}", access, gpa, other),
            }
        }
        // What it may read, it reads.
        let mut vcpu = Vcpu::new(&vm, &LINES_A, GPA_CODE, [LOAD, GPA_READ_ONLY as usize, 0]);
        assert_eq!(run_to_end(&mut vcpu, &LINES_A)[0], 0);
    }

    fn no_two_vms_are_given_the_same_memory() {
        let vm = vm_a();
        static mut TABLES_C: Tables = Tables::new();
        // SAFETY: nothing else has these tables.
        let tables = unsafe { &mut *&raw mut TABLES_C };
        let stolen = [Region { gpa: GPA_CODE, host: host(&raw mut MEMORY_A) + PAGE, size: PAGE, perm: Perm::RW }];
        assert_eq!(Vm::new(3, tables, &stolen).err(), Some(Error::Claimed(vm.vmid())));
    }

    // A software interrupt sent to A is A's: B, run in between and waiting for any, sees none.
    fn a_virtual_interrupt_reaches_only_its_guest() {
        let vm_a = vm_a();
        let vm_b = vm_b();
        let mut a = Vcpu::new(&vm_a, &LINES_A, GPA_CODE, [WAIT_SOFTWARE, 1, 0]);
        let mut b = Vcpu::new(&vm_b, &LINES_B, GPA_CODE, [SPIN, 200_000, 0]);
        LINES_A.send_software();
        let report_b = run_to_end(&mut b, &LINES_B);
        assert_eq!(report_b[..3], [0, 0, 0], "B took A's interrupt");
        let report_a = run_to_end(&mut a, &LINES_A);
        assert_eq!(report_a[0], 1);
    }

    // B leaves with its software interrupt and its timer both pending in the hart's CSRs, as it has
    // interrupts masked: A, run next, mustn't have either.
    fn pending_interrupts_stay_with_their_guest_across_a_switch() {
        let vm_a = vm_a();
        let vm_b = vm_b();
        let mut b = Vcpu::new(&vm_b, &LINES_B, GPA_CODE, [MASKED_YIELD, 0, 20_000]);
        let expect_yield =|b: &mut Vcpu| match b.run() {
            Exit::Hypercall { function: YIELD, .. } => {}
            other => panic!("B: {:?}", other),
        };
        expect_yield(&mut b);
        LINES_B.send_software();
        // B now takes it into hvip, waits for its timer to be due, and yields with both pending.
        expect_yield(&mut b);
        let mut a = Vcpu::new(&vm_a, &LINES_A, GPA_CODE, [SPIN, 200_000, 0]);
        assert_eq!(run_to_end(&mut a, &LINES_A)[..3], [0, 0, 0], "A took B's software interrupt or timer");
        let report = run_to_end(&mut b, &LINES_B);
        assert_eq!(report[0], 1, "B lost its software interrupt");
        assert_eq!(report[1], 1, "B lost its timer");
    }

    // An external interrupt, raised from the host's timer interrupt as a device's would be, held until
    // the guest says it's done with it.
    fn an_external_interrupt_is_held_until_the_guest_ends_it() {
        static RAISED: AtomicUsize = AtomicUsize::new(0);
        fn raise() {
            RAISED.fetch_add(1, SeqCst);
            LINES_A.raise_external();
        }
        static TIMER: hermes::sync::Timer = hermes::sync::Timer::new(Some(raise));
        let vm = vm_a();
        let mut vcpu = Vcpu::new(&vm, &LINES_A, GPA_CODE, [SPIN, 3_000_000, 0]);
        TIMER.start(1, 1).unwrap();
        let report = run_to_end(&mut vcpu, &LINES_A);
        TIMER.stop();
        LINES_A.lower_external();
        let raised = RAISED.load(SeqCst);
        assert!(raised > 0, "the timer never ran");
        assert!(report[2] > 0 && report[2] <= raised, "{} external interrupts for {} raised", report[2], raised);
    }

    // Each guest's own clock, from zero, and its timer, Sstc's vstimecmp.
    fn a_guests_timer_is_its_own_against_its_own_clock() {
        // Each deadline is the last one and a period: QEMU held up by the host for longer has the next
        // already due when the guest gets to its wfi, so it doesn't wait for that one. At 2 ms, the first
        // go of a guest's code just loaded, which QEMU translates afresh, was that long now and then
        // under load. So 20 ms, on the 10 MHz clock, and a try that waited less than once a period is
        // made again, from the guest's memory loaded afresh.
        for attempt in 1..=3 {
            let vm = vm_a();
            let mut vcpu = Vcpu::new(&vm, &LINES_A, GPA_CODE, [PERIODIC, 5, 200_000]);
            assert!(vcpu.guest_time() < 100_000, "the guest's clock didn't start at zero");
            let report = run_to_end(&mut vcpu, &LINES_A);
            assert_eq!(report[1], 5);
            if vcpu.counts.waits >= 5 {
                return;
            }
            assert!(attempt < 3, "only {} waits", vcpu.counts.waits);
            hermes::println!("try {attempt}: only {} waits; again", vcpu.counts.waits);
        }
    }
}

// Mixed criticality: a guest with a period to keep, on a thread above one that never stops, on one hart.
static CRITICAL_REPORT: [AtomicUsize; 4] = [const { AtomicUsize::new(0) }; 4];
static COUNT_AT_START: AtomicUsize = AtomicUsize::new(usize::MAX);
static COUNT_AT_END: AtomicUsize = AtomicUsize::new(0);
static BEST_EFFORT_DONE: AtomicBool = AtomicBool::new(false);
/// 1 ms, by the guest's clock of 10 MHz.
const PERIOD: usize = 10_000;
const PERIODS: usize = 50;

fn critical() {
    let vm = vm_a();
    let mut vcpu = Vcpu::new(&vm, &LINES_A, GPA_CODE, [PERIODIC, PERIODS, PERIOD]);
    COUNT_AT_START.store(data_word(&raw mut MEMORY_B, 4) as usize, SeqCst);
    let report = run_to_end(&mut vcpu, &LINES_A);
    COUNT_AT_END.store(data_word(&raw mut MEMORY_B, 4) as usize, SeqCst);
    for (slot, value) in CRITICAL_REPORT.iter().zip(report) {
        slot.store(value, SeqCst);
    }
}

fn best_effort() {
    let vm = vm_b();
    let mut vcpu = Vcpu::new(&vm, &LINES_B, GPA_CODE, [COUNT_FOR_EVER, 0, 0]);
    assert_eq!(vcpu.run(), Exit::Stopped);
    BEST_EFFORT_DONE.store(true, SeqCst);
}

hermes::thread!(CRITICAL, stack = 8192, priority = 10, critical);
hermes::thread!(BEST_EFFORT, stack = 8192, priority = 20, best_effort);

hermes::ktest! {
    fn a_critical_guest_keeps_its_period_beside_one_that_never_stops() {
        BEST_EFFORT.start();
        // Let it start counting, which it does only while nothing above it wants the CPU.
        hermes::time::sleep(5);
        CRITICAL.start();
        CRITICAL.join();
        LINES_B.stop();
        while !BEST_EFFORT_DONE.load(SeqCst) {
            hermes::time::sleep(1);
        }
        BEST_EFFORT.join();
        let periods = CRITICAL_REPORT[1].load(SeqCst);
        let worst = CRITICAL_REPORT[3].load(SeqCst);
        let (start, end) = (COUNT_AT_START.load(SeqCst), COUNT_AT_END.load(SeqCst));
        hermes::println!("hyp: {} periods, worst lateness {} us, the other guest counted {} meanwhile", periods, worst / 10, end - start);
        assert_eq!(periods, PERIODS);
        // Within a tick of the host's, as that's what a guest waiting is woken by, and a tick more.
        let tick = 10_000_000 / hermes_config::SYS_CLOCK_TICKS_PER_SEC as usize;
        assert!(worst <= 2 * tick + PERIOD / 2, "worst lateness {} cycles", worst);
        // And the waiting it did was the other guest's time: it got the CPU, between the periods.
        assert!(end > start, "the best-effort guest never ran while the critical one waited");
    }
}

hermes::ktest_main!("hyp");
