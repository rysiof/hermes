//! The kernel as a hypervisor, on RISC-V's hypervisor extension: virtual machines in VS-mode, each with
//! memory of its own by the G-stage (Sv39x4), virtual interrupts by `hvip`, and a timer of its own,
//! Sstc's `vstimecmp`, against a clock of its own, by `htimedelta`.
//!
//! A [`Vcpu`] is run by a thread of the kernel's, which [`Vcpu::run`] turns into the guest until the
//! guest does something only the hypervisor can answer: then it returns an [`Exit`]. So guests are
//! scheduled as the threads that run them are, by their priorities, and a guest that waits, with `wfi`,
//! waits as a thread does, for its next interrupt, and lets the CPU go to whatever's next. That's what
//! makes a critical guest and an untrusted one on one hart a partition rather than a race.
//!
//! What's the hypervisor's, and not left to the hardware:
//!
//! - No two guests have the same host memory: [`Vm::new`] claims it, or refuses.
//! - Every VS CSR, `hvip` and `vstimecmp` included, is a guest's own, put back on every entry, so what
//!   one guest set or was sent is never what another sees.
//! - `wfi` traps (`hstatus.VTW`), and blocks the thread until one of the guest's interrupts is due.
//!
//! See section 7.48 of docs/DESIGN.md.

use crate::lock::{KCell, KernelGuard};
use crate::sync::Semaphore;
use crate::time::{Timeout, cycles_to_micros};
use crate::{Arch, Cpu};
use core::sync::atomic::{AtomicBool, Ordering::SeqCst};
use hermes_arch::hyp::{self, GuestRegs, csr};
use hermes_kcore::riscv_gstage::{self, Access, ClaimError, Claims, GStage, GuestPageFault, MapError, Root, Table};

pub use hermes_kcore::riscv_gstage::Perm;

/// The lines of `hvip`, each at a VS interrupt's own bit. A guest sees them as its supervisor
/// software, timer and external interrupts, one bit lower.
const VSSIP: usize = 1 << 2;
const VSTIP: usize = 1 << 6;
const VSEIP: usize = 1 << 10;
/// All three are the guest's to take: none comes to the hypervisor.
const HIDELEG: usize = VSSIP | VSTIP | VSEIP;
const HSTATUS_SPV: usize = 1 << 7;
const HSTATUS_VTW: usize = 1 << 21;
const HSTATUS_VSXL_64: usize = 2 << 32;
const SSTATUS_SPP: usize = 1 << 8;
const HCOUNTEREN_TM: usize = 1 << 1;
const HENVCFG_STCE: usize = 1 << 63;
/// `vsie` has the guest's view: each line at its supervisor bit.
const VSIE_STIE: usize = 1 << 5;

const CAUSE_INTERRUPT: usize = 1 << 63;
const CAUSE_VS_ECALL: usize = 10;
const CAUSE_FETCH_GUEST_PAGE_FAULT: usize = 20;
const CAUSE_LOAD_GUEST_PAGE_FAULT: usize = 21;
const CAUSE_VIRTUAL_INSTRUCTION: usize = 22;
const CAUSE_STORE_GUEST_PAGE_FAULT: usize = 23;
const WFI: u32 = 0x1050_0073;

/// How many tables beside the root a guest's G-stage can have: enough for a few regions, each in
/// 2 MiB of guest-physical addresses or less.
pub const TABLES: usize = 8;

/// A guest's G-stage tables, for a `static`.
#[repr(C)]
pub struct Tables {
    root: Root,
    pool: [Table; TABLES],
}

impl Tables {
    pub const fn new() -> Self {
        Self {
            root: Root::new(),
            pool: [const { Table::new() }; TABLES],
        }
    }
}

impl Default for Tables {
    fn default() -> Self {
        Self::new()
    }
}

/// Host memory a guest has, at a guest-physical address. `host` is the kernel's address of it, which
/// is its physical one, as the kernel's map is the identity.
#[derive(Clone, Copy, Debug)]
pub struct Region {
    pub gpa: u64,
    pub host: u64,
    pub size: u64,
    pub perm: Perm,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Map(MapError),
    /// Some of the memory is that VM's.
    Claimed(u16),
    TooManyRegions,
    /// Zero, which is the host's, or past the 14 bits there are.
    BadVmid,
}

static CLAIMS: KCell<Claims<32>> = KCell::new(Claims::new());

/// A virtual machine: its identity, and its G-stage.
pub struct Vm {
    vmid: u16,
    hgatp: u64,
    gstage: GStage<'static>,
}

impl Vm {
    /// A VM with `regions` of memory, which no other VM may have. `vmid` tags its translations.
    pub fn new(vmid: u16, tables: &'static mut Tables, regions: &[Region]) -> Result<Self, Error> {
        if vmid == 0 || u32::from(vmid) >= 1 << riscv_gstage::VMID_BITS {
            return Err(Error::BadVmid);
        }
        {
            let mut guard = KernelGuard::lock();
            let claims = CLAIMS.get(&mut guard.token);
            for region in regions {
                if let Err(error) = claims.claim(vmid, region.host, region.size) {
                    claims.release(vmid);
                    return Err(match error {
                        ClaimError::Overlaps(owner) => Error::Claimed(owner),
                        ClaimError::Full => Error::TooManyRegions,
                    });
                }
            }
        }
        let mut gstage = GStage::new(&mut tables.root, &mut tables.pool);
        for region in regions {
            if let Err(error) = gstage.map(region.gpa, region.host, region.size, region.perm) {
                let mut guard = KernelGuard::lock();
                CLAIMS.get(&mut guard.token).release(vmid);
                return Err(Error::Map(error));
            }
        }
        let hgatp = riscv_gstage::hgatp(gstage.root_phys(), vmid);
        Ok(Self { vmid, hgatp, gstage })
    }

    pub fn vmid(&self) -> u16 {
        self.vmid
    }

    /// Where the guest's `gpa` is in the host, for `access`, as the hardware would find it.
    pub fn translate(&self, gpa: u64, access: Access) -> Result<u64, GuestPageFault> {
        self.gstage.translate(gpa, access)
    }
}

impl Drop for Vm {
    fn drop(&mut self) {
        let mut guard = KernelGuard::lock();
        CLAIMS.get(&mut guard.token).release(self.vmid);
    }
}

/// A guest's interrupt lines, which anything may raise, interrupt handlers included, and the doorbell
/// that wakes its vCPU's thread if the guest is waiting. For a `static`.
pub struct Lines {
    software: AtomicBool,
    external: AtomicBool,
    stop: AtomicBool,
    doorbell: Semaphore,
}

impl Lines {
    pub const fn new() -> Self {
        Self {
            software: AtomicBool::new(false),
            external: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            doorbell: Semaphore::new(0, 1),
        }
    }

    /// A software interrupt, as an IPI would be: pending until the guest clears its `sip.SSIP`.
    pub fn send_software(&'static self) {
        self.software.store(true, SeqCst);
        self.doorbell.give();
    }

    /// An external interrupt, as a device's line is: pending until it's lowered, by whatever stands
    /// for the guest's interrupt controller.
    pub fn raise_external(&'static self) {
        self.external.store(true, SeqCst);
        self.doorbell.give();
    }

    pub fn lower_external(&'static self) {
        self.external.store(false, SeqCst);
    }

    /// Makes `run` return [`Exit::Stopped`] at its next exit, which an interrupt of the host's is.
    pub fn stop(&'static self) {
        self.stop.store(true, SeqCst);
        self.doorbell.give();
    }
}

impl Default for Lines {
    fn default() -> Self {
        Self::new()
    }
}

/// Why a guest stopped, when it wasn't for something the hypervisor answers by itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Exit {
    /// `ecall`: the function in a7, its arguments in a0 to a3. The guest goes on past it, with a0 as
    /// [`Vcpu::set_result`] leaves it.
    Hypercall { function: usize, args: [usize; 4] },
    /// An access the G-stage doesn't allow, at the guest-physical address it tried.
    GuestPageFault { fault: GuestPageFault, pc: usize },
    /// Anything else the guest did that it can't handle itself.
    Fault { cause: usize, pc: usize, tval: usize },
    /// As [`Lines::stop`] asked.
    Stopped,
}

/// Exits the hypervisor answered without returning, by kind.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub interrupts: u32,
    pub waits: u32,
    pub entries: u32,
}

/// A guest's own copy of what's per hart: every VS CSR, and its clock.
#[derive(Clone, Copy)]
struct VsState {
    vsstatus: usize,
    vsie: usize,
    vstvec: usize,
    vsscratch: usize,
    vsepc: usize,
    vscause: usize,
    vstval: usize,
    vsatp: usize,
    vstimecmp: usize,
    htimedelta: usize,
    /// `hvip`'s software line as the guest left it, as clearing its `sip.SSIP` clears this.
    hvip: usize,
}

/// A virtual CPU of a [`Vm`], which one thread at a time runs.
pub struct Vcpu<'a> {
    regs: GuestRegs,
    vs: VsState,
    vm: &'a Vm,
    lines: &'static Lines,
    pub counts: Counts,
}

fn host_time() -> usize {
    let time: usize;
    // SAFETY: reads the time CSR, which mcounteren lets supervisor mode have.
    unsafe { core::arch::asm!("csrr {}, time", out(reg) time, options(nomem, nostack)) };
    time
}

impl<'a> Vcpu<'a> {
    /// A vCPU that starts at `entry`, a guest-physical address, with `args` in a0 to a2, in VS-mode
    /// with translation off, and a clock that starts at zero now.
    pub fn new(vm: &'a Vm, lines: &'static Lines, entry: u64, args: [usize; 3]) -> Self {
        let mut regs = GuestRegs::new();
        regs.pc = entry as usize;
        regs.x[10..13].copy_from_slice(&args);
        Self {
            regs,
            vs: VsState {
                vsstatus: 0,
                vsie: 0,
                vstvec: 0,
                vsscratch: 0,
                vsepc: 0,
                vscause: 0,
                vstval: 0,
                vsatp: 0,
                vstimecmp: usize::MAX,
                htimedelta: host_time().wrapping_neg(),
                hvip: 0,
            },
            vm,
            lines,
            counts: Counts::default(),
        }
    }

    /// Register `n` of the guest's, x0 to x31.
    pub fn reg(&self, n: usize) -> usize {
        self.regs.x[n]
    }

    pub fn pc(&self) -> usize {
        self.regs.pc
    }

    /// What a hypercall returns, in a0.
    pub fn set_result(&mut self, value: usize) {
        self.regs.x[10] = value;
    }

    /// The guest's clock: the host's, from when the vCPU was made.
    pub fn guest_time(&self) -> usize {
        host_time().wrapping_add(self.vs.htimedelta)
    }

    /// Whether any interrupt the guest has enabled is pending, as `wfi` would wake for.
    fn wakes(&self) -> bool {
        let mut pending = self.vs.hvip;
        if self.lines.software.load(SeqCst) {
            pending |= VSSIP;
        }
        if self.lines.external.load(SeqCst) {
            pending |= VSEIP;
        }
        if self.vs.vstimecmp <= self.guest_time() {
            pending |= VSTIP;
        }
        (pending >> 1) & self.vs.vsie != 0
    }

    /// Blocks until the guest has an interrupt it would wake for: its timer, by when that's due, or a
    /// line raised, by the doorbell.
    fn wait(&mut self) {
        while !self.wakes() && !self.lines.stop.load(SeqCst) {
            let timeout = if self.vs.vsie & VSIE_STIE != 0 && self.vs.vstimecmp != usize::MAX {
                let left = self.vs.vstimecmp.saturating_sub(self.guest_time());
                Timeout::from_micros(cycles_to_micros(left as u64) + 1)
            } else {
                Timeout::Forever
            };
            let _ = self.lines.doorbell.take(timeout);
        }
    }

    /// The guest, until it does something that's for the caller to answer.
    pub fn run(&mut self) -> Exit {
        loop {
            if self.lines.stop.load(SeqCst) {
                return Exit::Stopped;
            }
            let (cause, tval, htval) = self.enter();
            if cause & CAUSE_INTERRUPT != 0 {
                // The host's, which the kernel has now taken, as interrupts came back on.
                self.counts.interrupts += 1;
                continue;
            }
            let pc = self.regs.pc;
            match cause {
                CAUSE_VS_ECALL => {
                    self.regs.pc += 4;
                    let x = &self.regs.x;
                    return Exit::Hypercall {
                        function: x[17],
                        args: [x[10], x[11], x[12], x[13]],
                    };
                }
                CAUSE_FETCH_GUEST_PAGE_FAULT | CAUSE_LOAD_GUEST_PAGE_FAULT | CAUSE_STORE_GUEST_PAGE_FAULT => {
                    let access = match cause {
                        CAUSE_FETCH_GUEST_PAGE_FAULT => Access::Fetch,
                        CAUSE_LOAD_GUEST_PAGE_FAULT => Access::Load,
                        _ => Access::Store,
                    };
                    // htval has the address shifted right by two; the bits below are the guest's
                    // virtual address's, which with no VS-stage is the same.
                    let gpa = (htval << 2 | tval & 3) as u64;
                    return Exit::GuestPageFault {
                        fault: GuestPageFault { gpa, access },
                        pc,
                    };
                }
                CAUSE_VIRTUAL_INSTRUCTION if self.instruction_at(pc) == Some(WFI) => {
                    self.counts.waits += 1;
                    self.regs.pc += 4;
                    self.wait();
                }
                _ => return Exit::Fault { cause, pc, tval },
            }
        }
    }

    /// The instruction at the guest's `pc`, read through its G-stage as a fetch would be.
    fn instruction_at(&self, pc: usize) -> Option<u32> {
        let host = self.vm.translate(pc as u64, Access::Fetch).ok()?;
        // SAFETY: the host address of memory the guest has, which is mapped in the kernel's identity map.
        Some(unsafe { (host as *const u32).read_volatile() })
    }

    /// Puts the guest's state on the hart, runs it until it traps, and takes its state back. Returns
    /// `scause`, `stval` and `htval`.
    fn enter(&mut self) -> (usize, usize, usize) {
        self.counts.entries += 1;
        if self.lines.software.swap(false, SeqCst) {
            self.vs.hvip |= VSSIP;
        }
        let external = if self.lines.external.load(SeqCst) { VSEIP } else { 0 };
        let key = Cpu::irq_lock();
        let vs = &mut self.vs;
        let exit;
        // SAFETY: interrupts are off; every CSR written is the guest's, from this vCPU, or what keeps the
        // guest in its partition, and all of them go back to the host's after.
        unsafe {
            hyp::write::<{ csr::HGATP }>(self.vm.hgatp as usize);
            hyp::hfence_gvma();
            hyp::write::<{ csr::HEDELEG }>(0);
            hyp::write::<{ csr::HIDELEG }>(HIDELEG);
            hyp::write::<{ csr::HCOUNTEREN }>(HCOUNTEREN_TM);
            hyp::write::<{ csr::HENVCFG }>(HENVCFG_STCE);
            hyp::write::<{ csr::HTIMEDELTA }>(vs.htimedelta);
            hyp::write::<{ csr::VSSTATUS }>(vs.vsstatus);
            hyp::write::<{ csr::VSIE }>(vs.vsie);
            hyp::write::<{ csr::VSTVEC }>(vs.vstvec);
            hyp::write::<{ csr::VSSCRATCH }>(vs.vsscratch);
            hyp::write::<{ csr::VSEPC }>(vs.vsepc);
            hyp::write::<{ csr::VSCAUSE }>(vs.vscause);
            hyp::write::<{ csr::VSTVAL }>(vs.vstval);
            hyp::write::<{ csr::VSATP }>(vs.vsatp);
            hyp::write::<{ csr::VSTIMECMP }>(vs.vstimecmp);
            hyp::write::<{ csr::HVIP }>(vs.hvip & VSSIP | external);
            hyp::write::<{ csr::HSTATUS }>(HSTATUS_VSXL_64 | HSTATUS_SPV | HSTATUS_VTW);
            hyp::set::<{ csr::SSTATUS }>(SSTATUS_SPP);
            hyp::enter(&mut self.regs);
            exit = (
                hyp::read::<{ csr::SCAUSE }>(),
                hyp::read::<{ csr::STVAL }>(),
                hyp::read::<{ csr::HTVAL }>(),
            );
            vs.vsstatus = hyp::read::<{ csr::VSSTATUS }>();
            vs.vsie = hyp::read::<{ csr::VSIE }>();
            vs.vstvec = hyp::read::<{ csr::VSTVEC }>();
            vs.vsscratch = hyp::read::<{ csr::VSSCRATCH }>();
            vs.vsepc = hyp::read::<{ csr::VSEPC }>();
            vs.vscause = hyp::read::<{ csr::VSCAUSE }>();
            vs.vstval = hyp::read::<{ csr::VSTVAL }>();
            vs.vsatp = hyp::read::<{ csr::VSATP }>();
            vs.vstimecmp = hyp::read::<{ csr::VSTIMECMP }>();
            vs.hvip = hyp::read::<{ csr::HVIP }>() & VSSIP;
            // What's left in the VS CSRs is never taken in HS-mode, and the next guest's entry writes
            // every one of them, which is what keeps one guest's from another.
            hyp::write::<{ csr::HSTATUS }>(HSTATUS_VSXL_64);
            hyp::write::<{ csr::HGATP }>(0);
        }
        Cpu::irq_unlock(key);
        exit
    }
}
