//! The Secure image's half: attribution by the SAU, Non-secure state set up and started, and the
//! state of a fault that Non-secure state caused.
//!
//! What's Secure in the end is the more secure of what the SAU and the SoC's IDAU say, so the SAU
//! only ever opens up: with it on and no regions, everything is Secure. Memory and peripherals then
//! have the SoC's own controllers behind them, which are the board's business.

use core::arch::asm;

const SAU_CTRL: *mut u32 = 0xe000_edd0 as *mut u32;
const SAU_TYPE: *const u32 = 0xe000_edd4 as *const u32;
const SAU_RNR: *mut u32 = 0xe000_edd8 as *mut u32;
const SAU_RBAR: *mut u32 = 0xe000_eddc as *mut u32;
const SAU_RLAR: *mut u32 = 0xe000_ede0 as *mut u32;
const SAU_CTRL_ENABLE: u32 = 1;
const SAU_RLAR_ENABLE: u32 = 1;
const SAU_RLAR_NSC: u32 = 1 << 1;
/// The SAU's granule.
pub const SAU_GRANULE: usize = 32;

const SFSR: *mut u32 = 0xe000_ede4 as *mut u32;
const SFAR: *const u32 = 0xe000_ede8 as *const u32;
const CFSR: *mut u32 = 0xe000_ed28 as *mut u32;
const BFAR: *const u32 = 0xe000_ed38 as *const u32;
const AIRCR: *mut u32 = 0xe000_ed0c as *mut u32;
const AIRCR_VECTKEY: u32 = 0x05fa << 16;
/// Secure exceptions are above every Non-secure one: Non-secure priorities are folded into the
/// lower half. So a fault Non-secure state causes with interrupts masked is still taken here.
const AIRCR_PRIS: u32 = 1 << 14;
/// Left clear: BusFault, HardFault and NMI stay Secure, so an MPC's bus error comes here.
const AIRCR_BFHFNMINS: u32 = 1 << 13;
const AIRCR_SYSRESETREQS: u32 = 1 << 3;
const SHCSR: *mut u32 = 0xe000_ed24 as *mut u32;
const SHCSR_MEMFAULTENA: u32 = 1 << 16;
const SHCSR_BUSFAULTENA: u32 = 1 << 17;
const SHCSR_USGFAULTENA: u32 = 1 << 18;
const SHCSR_SECUREFAULTENA: u32 = 1 << 19;
const NVIC_ITNS: *mut u32 = 0xe000_e380 as *mut u32;
const NVIC_ISER: *mut u32 = 0xe000_e100 as *mut u32;
const NVIC_IPR: *mut u8 = 0xe000_e400 as *mut u8;
/// The Non-secure alias of VTOR, which only Secure state can see.
const VTOR_NS: *mut u32 = 0xe002_ed08 as *mut u32;

/// One region of the SAU: Non-secure, or Non-secure callable.
#[derive(Clone, Copy, Debug)]
pub struct SauRegion {
    pub base: usize,
    /// One past the end.
    pub end: usize,
    pub callable: bool,
}

#[derive(Debug)]
pub enum SauError {
    /// More than the SAU has.
    TooMany { wanted: usize, has: usize },
    /// Not on the SAU's 32-byte granule, or empty.
    Unaligned(SauRegion),
}

/// How many regions the SAU has.
pub fn sau_regions() -> usize {
    // SAFETY: a read-only register.
    (unsafe { SAU_TYPE.read_volatile() } & 0xff) as usize
}

/// Programs the SAU with `regions`, the rest of its regions off, and turns it on. Everything not
/// in one of them is Secure.
pub fn sau_configure(regions: &[SauRegion]) -> Result<(), SauError> {
    let has = sau_regions();
    if regions.len() > has {
        return Err(SauError::TooMany {
            wanted: regions.len(),
            has,
        });
    }
    for region in regions {
        if region.base % SAU_GRANULE != 0 || region.end % SAU_GRANULE != 0 || region.end <= region.base {
            return Err(SauError::Unaligned(*region));
        }
    }
    // SAFETY: the SAU's registers, from Secure state, before anything Non-secure exists that its
    // regions changing under it could surprise.
    unsafe {
        SAU_CTRL.write_volatile(0);
        for index in 0..has {
            SAU_RNR.write_volatile(index as u32);
            match regions.get(index) {
                Some(region) => {
                    SAU_RBAR.write_volatile(region.base as u32);
                    let nsc = if region.callable { SAU_RLAR_NSC } else { 0 };
                    SAU_RLAR.write_volatile((region.end - SAU_GRANULE) as u32 | nsc | SAU_RLAR_ENABLE);
                }
                None => SAU_RLAR.write_volatile(0),
            }
        }
        SAU_CTRL.write_volatile(SAU_CTRL_ENABLE);
        asm!("dsb", "isb", options(nostack, preserves_flags));
    }
    Ok(())
}

/// Says how exceptions are shared out: Secure ones first, BusFault and HardFault kept here, and
/// the faults this side reports turned on. Then every interrupt line goes to Non-secure state,
/// but those in `secure_lines`, which are enabled here at the highest priority.
pub fn setup_exceptions(lines: usize, secure_lines: &[u32]) {
    // SAFETY: the System Control Block's and NVIC's own registers, from Secure state. Nothing
    // else is running.
    unsafe {
        let aircr = AIRCR.read_volatile() & 0xffff & !(AIRCR_BFHFNMINS | AIRCR_SYSRESETREQS);
        AIRCR.write_volatile(AIRCR_VECTKEY | aircr | AIRCR_PRIS);
        SHCSR.write_volatile(
            SHCSR.read_volatile() | SHCSR_MEMFAULTENA | SHCSR_BUSFAULTENA | SHCSR_USGFAULTENA | SHCSR_SECUREFAULTENA,
        );
        for word in 0..lines.div_ceil(32) {
            let mut nonsecure = u32::MAX;
            for &line in secure_lines {
                if line as usize / 32 == word {
                    nonsecure &= !(1 << (line % 32));
                }
            }
            NVIC_ITNS.add(word).write_volatile(nonsecure);
        }
        for &line in secure_lines {
            NVIC_IPR.add(line as usize).write_volatile(0);
            NVIC_ISER.add(line as usize / 32).write_volatile(1 << (line % 32));
        }
        asm!("dsb", "isb", options(nostack, preserves_flags));
    }
}

/// Starts the Non-secure image whose vector table is at `vectors`: its VTOR, its main stack from
/// the table, and its reset handler in Non-secure thread mode, privileged. From then on, calls
/// into this image run on `call_stack_top` down to `call_stack_limit`, on PSP, and this image's
/// handlers on MSP, which is left where it is.
///
/// # Safety
///
/// `vectors` must be a Non-secure image's table, in memory the SAU and the SoC give to Non-secure
/// state, and the call stack must be this image's and nothing else's.
pub unsafe fn enter_nonsecure(vectors: usize, call_stack_top: usize, call_stack_limit: usize) -> ! {
    // SAFETY: as the caller vouches. The table's first two words are the image's initial stack
    // and its reset handler, which BXNS wants with the Thumb bit clear, to say Non-secure state.
    unsafe {
        let table = vectors as *const usize;
        let stack = table.read_volatile();
        let reset = table.add(1).read_volatile() & !1;
        VTOR_NS.write_volatile(vectors as u32);
        asm!(
            "msr msp_ns, r4",
            "msr psplim, r5",
            "msr psp, r8",
            // From here, Secure thread mode is on PSP: the stack calls into this image will use.
            "movs r0, #2",
            "msr control, r0",
            "isb",
            // Nothing of this image's goes across in a register but the address it goes to.
            "movs r0, #0",
            "movs r1, #0",
            "movs r2, #0",
            "movs r3, #0",
            "mov r4, r0",
            "mov r5, r0",
            "mov r8, r0",
            "mov r12, r0",
            "mov lr, r0",
            "msr apsr_nzcvq, r0",
            "bxns r10",
            in("r4") stack,
            in("r5") call_stack_limit,
            in("r8") call_stack_top,
            in("r10") reset,
            options(noreturn),
        )
    }
}

/// The fault status this side has, read and then cleared for the next one.
#[derive(Clone, Copy, Debug)]
pub struct FaultStatus {
    pub sfsr: u32,
    pub sfar: u32,
    pub cfsr: u32,
    pub bfar: u32,
}

pub fn take_fault_status() -> FaultStatus {
    // SAFETY: the fault status registers, which are cleared by writing their bits back.
    unsafe {
        let status = FaultStatus {
            sfsr: SFSR.read_volatile(),
            sfar: SFAR.read_volatile(),
            cfsr: CFSR.read_volatile(),
            bfar: BFAR.read_volatile(),
        };
        SFSR.write_volatile(status.sfsr);
        CFSR.write_volatile(status.cfsr);
        status
    }
}

/// EXC_RETURN's bits, as a handler here finds it in LR.
pub mod exc_return {
    /// The frame is on a Secure stack: what was interrupted was Secure.
    pub const S: usize = 1 << 6;
    /// The frame is on the process stack.
    pub const SPSEL: usize = 1 << 2;
}

/// Where the hardware stacked the frame of what a handler here interrupted, if that was in
/// Non-secure state, from the handler's EXC_RETURN.
pub fn nonsecure_frame(exc_return: usize) -> Option<*mut u32> {
    if exc_return & exc_return::S != 0 {
        return None;
    }
    let sp: usize;
    // SAFETY: reads the banked stack pointers, which Secure state can always see.
    unsafe {
        if exc_return & exc_return::SPSEL != 0 {
            asm!("mrs {}, psp_ns", out(reg) sp, options(nomem, nostack, preserves_flags));
        } else {
            asm!("mrs {}, msp_ns", out(reg) sp, options(nomem, nostack, preserves_flags));
        }
    }
    Some(sp as *mut u32)
}

/// Moves the stacked PC of a Non-secure frame past the instruction there, which is what faulted,
/// and answers where that was.
///
/// # Safety
///
/// `frame` must be from `nonsecure_frame`, for a precise fault: the stacked PC is then the
/// instruction that faulted, and it's Non-secure state's to read.
pub unsafe fn step_over(frame: *mut u32) -> u32 {
    const PC: usize = 6;
    // SAFETY: as the caller vouches; the read goes to Non-secure memory as a Non-secure access.
    unsafe {
        let pc = frame.add(PC).read_volatile();
        let first = (pc as usize as *const u16).read_volatile();
        // The first halfword of a 32-bit Thumb instruction starts 0b11101, 0b11110 or 0b11111.
        let wide = first >> 11 >= 0b11101;
        frame.add(PC).write_volatile(pc + if wide { 4 } else { 2 });
        pc
    }
}
