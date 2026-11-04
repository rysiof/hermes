//! The Secure image of `qemu_cortex_m33_ns`: partitions the AN505 between Secure and Non-secure
//! state, starts the Non-secure image, takes its calls, and hears about its faults. It has no
//! kernel and no threads; it's built against the Non-secure board's devicetree, which says what to
//! give away. It runs PSA's secure services, `hermes_psa`, behind one more veneer, after checking
//! and copying in every buffer the caller passes. See `docs/DESIGN.md` §7.40.
#![no_std]
#![no_main]

mod an505;
mod services;

use core::arch::{asm, global_asm};
use core::fmt::{self, Write};
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering::SeqCst};
use hermes_tz::abi::{self, Call, Fault, FaultKind};
use hermes_tz::{cmse, secure};

#[cfg(not(CONFIG_TRUSTED_EXECUTION_SECURE))]
compile_error!("the Secure image is built with CONFIG_TRUSTED_EXECUTION_SECURE, by its secure.conf");

global_asm!(
    r#"
    .syntax unified
    .thumb

    // At the start of the image, where VTOR_S points out of reset.
    .section .vectors, "a"
    .balign 1024
    .word __msp_top
    .word __secure_reset
    .rept 14
    .word __secure_exception
    .endr
    .rept {lines}
    .word __secure_exception
    .endr

    .section .text.__secure_reset, "ax"
    .thumb_func
    .global __secure_reset
__secure_reset:
    cpsid i
    ldr r0, =__msp_limit
    msr msplim, r0
    ldr r0, =__data_start
    ldr r1, =__data_end
    ldr r2, =__data_load
1:  cmp r0, r1
    bhs 2f
    ldr r3, [r2], #4
    str r3, [r0], #4
    b 1b
2:  ldr r0, =__bss_start
    ldr r1, =__bss_end
    movs r3, #0
3:  cmp r0, r1
    bhs 4f
    str r3, [r0], #4
    b 3b
4:  bl secure_main
5:  b 5b

    // Every exception and interrupt this image takes, which is only faults and the PPCs' line.
    .section .text.__secure_exception, "ax"
    .thumb_func
__secure_exception:
    mov r0, lr
    mrs r1, ipsr
    push {{r4, lr}}
    bl secure_exception
    pop {{r4, pc}}

    // An entry point: the Rust function, and then nothing of this image's left in a register it
    // doesn't answer in, r0 and r1, nor in the flags. r4-r11 are the caller's again, by AAPCS.
    // The return address SG left has bit 0 clear, so BXNS goes back to Non-secure state.
    .macro secure_entry name, function
    .section .text.\name, "ax"
    .thumb_func
\name:
    push {{r4, lr}}
    bl \function
    pop {{r4, lr}}
    movs r2, #0
    movs r3, #0
    mov r12, r2
    msr apsr_nzcvq, r2
    bxns lr
    .endm

    secure_entry __entry_version, call_version
    secure_entry __entry_counter_add, call_counter_add
    secure_entry __entry_wait_flag, call_wait_flag
    secure_entry __entry_expect_fault, call_expect_fault
    secure_entry __entry_last_fault, call_last_fault
    secure_entry __entry_overlaps, call_overlaps
    secure_entry __entry_psa, call_psa

    // The veneers, in hermes_tz::abi::Call's order, alone in the memory the SAU marks Non-secure
    // callable. Each is the only place an SG is.
    .section .gnu.sgstubs, "ax"
    .balign 32
    sg
    b.w __entry_version
    sg
    b.w __entry_counter_add
    sg
    b.w __entry_wait_flag
    sg
    b.w __entry_expect_fault
    sg
    b.w __entry_last_fault
    sg
    b.w __entry_overlaps
    sg
    b.w __entry_psa
    "#,
    lines = const an505::IRQ_LINES,
);

unsafe extern "C" {
    static __secure_flash_start: u8;
    static __secure_calls_start: u8;
    static __secure_calls_end: u8;
    static __secure_sram_start: u8;
    static __call_stack_top: u8;
    static __call_stack_limit: u8;
    static __secure_image_end: u8;
    static __its_start: u8;
    static __its_end: u8;
}

/// The console, which is the Non-secure image's: at its Secure alias until that's handed over.
struct Console;

static CONSOLE_BASE: AtomicU32 = AtomicU32::new(0);

const UART_DATA: usize = 0x0;
const UART_STATE: usize = 0x4;
const UART_CTRL: usize = 0x8;
const UART_BAUDDIV: usize = 0x10;
const UART_STATE_TX_FULL: u32 = 1;
const UART_CTRL_TX_ENABLE: u32 = 1;

impl Write for Console {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let base = CONSOLE_BASE.load(SeqCst) as usize;
        for byte in s.bytes() {
            // SAFETY: the CMSDK UART's registers, which this image set up.
            unsafe {
                while ((base + UART_STATE) as *const u32).read_volatile() & UART_STATE_TX_FULL != 0 {}
                ((base + UART_DATA) as *mut u32).write_volatile(u32::from(byte));
            }
        }
        Ok(())
    }
}

macro_rules! say {
    ($($arg:tt)*) => {{ let _ = writeln!(Console, $($arg)*); }};
}

/// Ends the run, as the Non-secure image would on failure: by semihosting.
fn fail() -> ! {
    // SAFETY: semihosting's SYS_EXIT with ADP_Stopped_RunTimeError; QEMU stops.
    unsafe { asm!("bkpt #0xab", in("r0") 0x18, in("r1") 0x20023, options(noreturn)) }
}

macro_rules! fatal {
    ($($arg:tt)*) => {{ say!("hermes secure: {}", format_args!($($arg)*)); fail() }};
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    fatal!("panic: {info}")
}

fn address_of(symbol: &u8) -> usize {
    symbol as *const u8 as usize
}

/// Every enabled device in the Non-secure board's devicetree, of the kinds an AN505 has, with
/// where it is.
fn nonsecure_devices(mut each: impl FnMut(&'static str, usize)) {
    macro_rules! device {
        ($node:ident) => {
            each(hermes_dt::nodes::$node::PATH, hermes_dt::nodes::$node::REG_ADDR)
        };
    }
    hermes_dt::dt_foreach_okay_arm_cmsdk_uart!(device);
    hermes_dt::dt_foreach_okay_arm_pl022!(device);
    hermes_dt::dt_foreach_okay_arm_pl08x!(device);
    hermes_dt::dt_foreach_okay_arm_versatile_i2c!(device);
    hermes_dt::dt_foreach_okay_arm_mps2_scc!(device);
    hermes_dt::dt_foreach_okay_arm_mps2_fpgaio_gpio!(device);
    hermes_dt::dt_foreach_okay_arm_cmsdk_timer!(device);
    hermes_dt::dt_foreach_okay_arm_cmsdk_dtimer!(device);
    hermes_dt::dt_foreach_okay_arm_cmsdk_watchdog!(device);
    hermes_dt::dt_foreach_okay_arm_pl031!(device);
}

/// The Secure alias of a Non-secure address, which is the same with bit 28 set.
const SECURE_ALIAS: usize = 1 << 28;

#[unsafe(no_mangle)]
extern "C" fn secure_main() -> ! {
    use hermes_dt::chosen;
    use hermes_dt::labels::{secure_calls, secure_flash, secure_sram};

    let console = chosen::console::REG_ADDR;
    CONSOLE_BASE.store((console | SECURE_ALIAS) as u32, SeqCst);
    // SAFETY: the console's registers at their Secure alias, which the PPC allows until it's given away.
    unsafe {
        (((console | SECURE_ALIAS) + UART_BAUDDIV) as *mut u32).write_volatile(16);
        (((console | SECURE_ALIAS) + UART_CTRL) as *mut u32).write_volatile(UART_CTRL_TX_ENABLE);
    }

    // SAFETY: symbols from the linker script, only for their addresses.
    let (flash, calls, calls_end, sram) = unsafe {
        (
            address_of(&__secure_flash_start),
            address_of(&__secure_calls_start),
            address_of(&__secure_calls_end),
            address_of(&__secure_sram_start),
        )
    };
    if (flash, calls, sram) != (secure_flash::REG_ADDR, secure_calls::REG_ADDR, secure_sram::REG_ADDR) {
        fatal!("secure.ld and the devicetree disagree: {flash:#x} {calls:#x} {sram:#x}");
    }

    let block = an505::identify().unwrap_or_else(|e| fatal!("not an AN505: {e}"));
    let code = (chosen::flash::REG_ADDR, chosen::flash::REG_SIZE);
    let data = (chosen::sram::REG_ADDR, chosen::sram::REG_SIZE);
    for (base, _) in [code, data] {
        if base & SECURE_ALIAS != 0 {
            fatal!("Non-secure memory at {base:#x} is at a Secure alias");
        }
    }
    if data.0 < an505::SRAM_WINDOW.0 || data.0 + data.1 > an505::SRAM_WINDOW.1 {
        fatal!("Non-secure data at {:#x} isn't in the expansion SSRAMs", data.0);
    }
    // What's measured for attestation, before any of it is Non-secure state's: this image's code
    // and what it loads, and all of the Non-secure image's code memory, as QEMU's loader left it,
    // at its Secure alias while the MPC still says it's Secure.
    // SAFETY: symbols from the linker script, only for their addresses.
    let image_end = unsafe { address_of(&__secure_image_end) };
    let measured = services::measure(flash, image_end, code.0 | SECURE_ALIAS, code.1);
    let storage = services::Storage::from_devicetree(
        // SAFETY: as above.
        unsafe { (address_of(&__its_start), address_of(&__its_end)) },
    )
    .unwrap_or_else(|e| fatal!("{e}"));
    an505::mpc_open(storage.ps.0, storage.ps.1).unwrap_or_else(|e| fatal!("{e}"));
    // Attribution opens windows: all of the Non-secure image's code, both expansion SSRAMs, every
    // peripheral, and the veneers as Non-secure callable. The MPCs then give away the memory in
    // the window that's really Non-secure state's, and the PPCs the peripherals.
    let regions = [
        secure::SauRegion {
            base: code.0,
            end: code.0 + code.1,
            callable: false,
        },
        secure::SauRegion {
            base: an505::SRAM_WINDOW.0,
            end: an505::SRAM_WINDOW.1,
            callable: false,
        },
        secure::SauRegion {
            base: an505::PERIPHERAL_WINDOW.0,
            end: an505::PERIPHERAL_WINDOW.1,
            callable: false,
        },
        secure::SauRegion {
            base: calls,
            end: calls + secure_calls::REG_SIZE,
            callable: true,
        },
    ];
    an505::mpc_open(code.0, code.1).unwrap_or_else(|e| fatal!("{e}"));
    an505::mpc_open(data.0, data.1).unwrap_or_else(|e| fatal!("{e}"));
    secure::sau_configure(&regions).unwrap_or_else(|e| fatal!("SAU: {e:?}"));
    an505::mpc_bus_errors();
    an505::secctl_setup();
    let mut given = 0;
    nonsecure_devices(|path, address| {
        if !(an505::PERIPHERAL_WINDOW.0..an505::PERIPHERAL_WINDOW.1).contains(&address) {
            fatal!("{path} isn't at a Non-secure peripheral address");
        }
        an505::ppc_open(address).unwrap_or_else(|e| fatal!("{path}: {e}"));
        given += 1;
    });
    secure::setup_exceptions(an505::IRQ_LINES, &[an505::MPC_IRQ, an505::PPC_IRQ]);
    // The console is Non-secure state's from here, and so at its Non-secure alias, as is all of it.
    CONSOLE_BASE.store(console as u32, SeqCst);
    let started = services::start(storage, measured).unwrap_or_else(|e| fatal!("{e}"));

    say!(
        "hermes secure: security controller {:#x}, MPCs {:#x} with {} byte blocks, SAU of {} regions",
        an505::SECCTL,
        an505::MPCS[0].regs,
        block,
        secure::sau_regions()
    );
    say!(
        "hermes secure: Non-secure code {:#x}+{:#x}, data {:#x}+{:#x}, {} peripheral(s), {} calls at {:#x}",
        code.0,
        code.1,
        data.0,
        data.1,
        given,
        (calls_end - calls) / abi::VENEER_BYTES,
        calls
    );
    say!("hermes secure: {started}");
    // SAFETY: the Non-secure image's table is at the start of its code, which is now its own, and
    // the call stack is this image's alone. Secure interrupts, the PPCs', are wanted from now on.
    unsafe {
        asm!("cpsie i", options(nomem, nostack));
        secure::enter_nonsecure(code.0, address_of(&__call_stack_top), address_of(&__call_stack_limit))
    }
}

/// Whether the next fault from Non-secure state is expected, and what the last expected one was.
static EXPECTING: AtomicBool = AtomicBool::new(false);
static LAST_LOW: AtomicU32 = AtomicU32::new(0);
static LAST_HIGH: AtomicU32 = AtomicU32::new(0);

fn record(fault: Fault) {
    let word = fault.to_word();
    LAST_HIGH.store((word >> 32) as u32, SeqCst);
    LAST_LOW.store(word as u32, SeqCst);
}

const IPSR_HARDFAULT: u32 = 3;
const IPSR_MEMMANAGE: u32 = 4;
const IPSR_BUSFAULT: u32 = 5;
const IPSR_USAGEFAULT: u32 = 6;
const IPSR_SECUREFAULT: u32 = 7;
const IPSR_FIRST_IRQ: u32 = 16;

#[unsafe(no_mangle)]
extern "C" fn secure_exception(exc_return: usize, ipsr: u32) {
    let frame = secure::nonsecure_frame(exc_return);
    let from = if frame.is_some() { "Non-secure" } else { "Secure" };
    if ipsr == IPSR_FIRST_IRQ + an505::PPC_IRQ {
        let violations = an505::ppc_take_violations();
        if violations == 0 {
            // The line is level, and may still have been high as this was taken: once cleared,
            // there's nothing to say.
            return;
        }
        if !EXPECTING.swap(false, SeqCst) {
            fatal!("a PPC refused an access from {from} state: SECPPCINTSTAT {violations:#x}");
        }
        record(Fault {
            kind: FaultKind::PpcViolation,
            status: violations,
            address: 0,
        });
        return;
    }
    let name = match ipsr {
        IPSR_HARDFAULT => "HardFault",
        IPSR_MEMMANAGE => "MemManage",
        IPSR_BUSFAULT => "BusFault",
        IPSR_USAGEFAULT => "UsageFault",
        IPSR_SECUREFAULT => "SecureFault",
        _ => fatal!("exception {ipsr} from {from} state, which nothing here takes"),
    };
    let status = secure::take_fault_status();
    let kind = match ipsr {
        IPSR_SECUREFAULT => Some(FaultKind::SecureFault),
        IPSR_BUSFAULT => Some(FaultKind::BusFault),
        _ => None,
    };
    if let (Some(frame), Some(kind)) = (frame, kind)
        && EXPECTING.swap(false, SeqCst)
    {
        let (bits, address) = match kind {
            FaultKind::SecureFault => (
                status.sfsr,
                if status.sfsr & abi::sfsr::SFARVALID != 0 {
                    status.sfar
                } else {
                    0
                },
            ),
            _ => {
                let bfsr = status.cfsr >> 8 & 0xff;
                (
                    bfsr,
                    if bfsr & abi::bfsr::BFARVALID != 0 {
                        status.bfar
                    } else {
                        0
                    },
                )
            }
        };
        // SAFETY: a precise fault from Non-secure state, by its frame.
        unsafe { secure::step_over(frame) };
        record(Fault {
            kind,
            status: bits,
            address,
        });
        return;
    }
    // SAFETY: the frame is Non-secure state's, and its PC is what faulted, or near it.
    let pc = frame.map_or(0, |f| unsafe { f.add(6).read_volatile() });
    fatal!(
        "{name} from {from} state at {pc:#x}: SFSR {:#x} SFAR {:#x} CFSR {:#x} BFAR {:#x}",
        status.sfsr,
        status.sfar,
        status.cfsr,
        status.bfar
    )
}

#[unsafe(no_mangle)]
extern "C" fn call_version(_: u32, _: u32, _: u32) -> u64 {
    abi::MAGIC
}

static COUNTER: AtomicU32 = AtomicU32::new(0);
static INSIDE: AtomicBool = AtomicBool::new(false);
static OVERLAPS: AtomicU32 = AtomicU32::new(0);

/// Reads, spins, then writes: if two calls were ever inside at once, one's addition would be lost,
/// and the second to come in counts it.
#[unsafe(no_mangle)]
extern "C" fn call_counter_add(add: u32, spin: u32, _: u32) -> u64 {
    if INSIDE.swap(true, SeqCst) {
        OVERLAPS.fetch_add(1, SeqCst);
    }
    let before = COUNTER.load(SeqCst);
    for _ in 0..spin {
        core::hint::spin_loop();
        core::hint::black_box(());
    }
    let after = before.wrapping_add(add);
    COUNTER.store(after, SeqCst);
    INSIDE.store(false, SeqCst);
    u64::from(after)
}

/// Whether all of `address..address + len` is in the memory the MPCs give Non-secure state for
/// its code and data: not Protected Storage's medium, which only the services use.
fn given_away(address: usize, len: usize) -> bool {
    use hermes_dt::chosen::{flash, sram};
    [(flash::REG_ADDR, flash::REG_SIZE), (sram::REG_ADDR, sram::REG_SIZE)]
        .iter()
        .any(|&(base, size)| address >= base && address.checked_add(len).is_some_and(|end| end <= base + size))
}

#[unsafe(no_mangle)]
extern "C" fn call_wait_flag(address: u32, limit: u32, _: u32) -> u64 {
    let address = address as usize;
    // Never read on the caller's behalf what the caller couldn't read itself. TT knows what the SAU
    // and IDAU say, but not the MPCs, so it has to be in memory this image gave away, too.
    if !address.is_multiple_of(4) || !given_away(address, 4) || !cmse::nonsecure_may_access(address, 4, false) {
        return abi::REFUSED;
    }
    for looked in 1..=limit {
        // SAFETY: Non-secure memory, as TTA says, read as Non-secure state would.
        if unsafe { (address as *const u32).read_volatile() } != 0 {
            return u64::from(looked);
        }
        core::hint::spin_loop();
    }
    abi::TIMED_OUT
}

#[unsafe(no_mangle)]
extern "C" fn call_expect_fault(_: u32, _: u32, _: u32) -> u64 {
    LAST_LOW.store(0, SeqCst);
    LAST_HIGH.store(0, SeqCst);
    EXPECTING.store(true, SeqCst);
    0
}

#[unsafe(no_mangle)]
extern "C" fn call_last_fault(_: u32, _: u32, _: u32) -> u64 {
    // Nothing here can fault in between: the fault expected came before this call, or never will.
    EXPECTING.store(false, SeqCst);
    u64::from(LAST_HIGH.swap(0, SeqCst)) << 32 | u64::from(LAST_LOW.swap(0, SeqCst))
}

#[unsafe(no_mangle)]
extern "C" fn call_overlaps(_: u32, _: u32, _: u32) -> u64 {
    u64::from(OVERLAPS.load(SeqCst))
}

/// Whether Non-secure state could itself read, or with `write` write, all of `address..address +
/// len`, and it's in memory this image gave away. Nothing is read or written for a caller without
/// this: TT knows the SAU and the IDAU, and the given memory stands for the MPCs, which TT doesn't
/// know.
fn nonsecure_buffer(address: usize, len: usize, write: bool) -> bool {
    len == 0 || (given_away(address, len) && cmse::nonsecure_may_access(address, len, write))
}

#[unsafe(no_mangle)]
extern "C" fn call_psa(control: u32, in_vec: u32, out_vec: u32) -> u64 {
    services::call(control, in_vec as usize, out_vec as usize).to_answer()
}

const _: () = assert!(abi::CALLS == 7 && Call::Psa as usize == 6);
