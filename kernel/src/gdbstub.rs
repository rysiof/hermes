//! A GDB stub, after Zephyr's `subsys/debug/gdbstub`: a host's GDB, on the far end of the UART chosen as
//! `hermes,gdbstub-uart`, stops the image at breakpoints, reads and writes its registers and memory, and
//! steps it, with no JTAG and nothing of QEMU's own gdbserver.
//!
//! The port's trap path saves the registers in GDB's order for its arch and calls
//! [`hermes_gdbstub_trap`], with interrupts masked, on a breakpoint or a step: x86's vectors 1 and 3, and
//! on Cortex-A the prefetch abort that `bkpt` raises. The protocol is `hermes_kcore::gdbstub`'s, and the
//! UART is polled, so nothing else runs while GDB has the CPU. With `GDBSTUB_ENTER_IMMEDIATELY` the
//! first stop is at boot, before the kernel's threads, for GDB to connect to; otherwise it's the first
//! [`breakpoint`] the image calls.
//!
//! GDB may read and write only RAM: the devicetree's `hermes,sram`. See §7.58 of the design.

use hermes_arch::gdb;
use hermes_drivers::serial::Uart;
use hermes_kcore::gdbstub::{Link, Machine, Slot, Stub};

#[cfg(not(CONFIG_GDBSTUB_SERIAL_BACKEND))]
compile_error!("GDBSTUB needs a backend, and the serial one is the only one there is");

macro_rules! gdbstub_uart {
    (hermes_ns16550_pio, $node:ident) => {
        type Device = hermes_drivers::serial::ns16550_pio::Ns16550Pio;
    };
    (ns16550, $node:ident) => {
        type Device = hermes_drivers::serial::ns16550::Ns16550;
    };
    (arm_pl011, $node:ident) => {
        type Device = hermes_drivers::serial::pl011::Pl011;
    };
}
hermes_dt::dt_chosen_gdbstub_uart!(gdbstub_uart);

const BUF: usize = hermes_config::GDBSTUB_BUF_SZ as usize;
/// GDB's own breakpoints at once.
const BREAKPOINTS: usize = 16;
const RAM: (usize, usize) = (hermes_dt::chosen::sram::REG_ADDR, hermes_dt::chosen::sram::REG_SIZE);

/// The `g` packet, which is every register, and the `G` that writes them, have to fit.
const _: () = {
    let mut bytes = 0;
    let mut n = 0;
    while n < gdb::LAYOUT.len() {
        bytes += match gdb::LAYOUT[n] {
            Slot::Word(_) => 4,
            Slot::Absent(len) => len,
        };
        n += 1;
    }
    assert!(BUF > bytes * 2, "GDBSTUB_BUF_SZ is too small for this arch's g packet");
};

static UART: Device = Device::new(hermes_dt::chosen::gdbstub_uart::REG_ADDR);

/// Only ever used by [`hermes_gdbstub_trap`], which interrupts are masked for, and which can't be
/// re-entered: the stub runs nothing that traps to it, and on one CPU, by `!SMP`.
static mut STUB: Stub<BUF, BREAKPOINTS> = Stub::new();

struct Serial;

impl Link for Serial {
    fn read(&mut self) -> u8 {
        loop {
            if let Some(byte) = UART.poll_in() {
                return byte;
            }
            core::hint::spin_loop();
        }
    }

    fn write(&mut self, byte: u8) {
        UART.putc(byte);
    }
}

/// The CPU as the trap left it.
struct Stopped<'a> {
    frame: &'a mut [u32],
}

/// Whether all of `[address, address + len)` is RAM.
fn in_ram(address: usize, len: usize) -> bool {
    address >= RAM.0 && address.checked_add(len).is_some_and(|end| end <= RAM.0 + RAM.1)
}

impl Machine for Stopped<'_> {
    fn layout(&self) -> &'static [Slot] {
        gdb::LAYOUT
    }

    fn frame(&mut self) -> &mut [u32] {
        self.frame
    }

    fn read_memory(&mut self, address: usize, out: &mut [u8]) -> bool {
        if !in_ram(address, out.len()) {
            return false;
        }
        for (offset, byte) in out.iter_mut().enumerate() {
            // SAFETY: RAM, which the kernel maps for itself, and nothing else runs while this does.
            *byte = unsafe { ((address + offset) as *const u8).read_volatile() };
        }
        true
    }

    fn write_memory(&mut self, address: usize, data: &[u8]) -> bool {
        if !in_ram(address, data.len()) {
            return false;
        }
        for (offset, byte) in data.iter().enumerate() {
            // SAFETY: as for reading; what's written is GDB's to say, as debugging is.
            unsafe { ((address + offset) as *mut u8).write_volatile(*byte) };
        }
        true
    }

    fn write_code(&mut self, address: usize, data: &[u8]) -> bool {
        if !in_ram(address, data.len()) {
            return false;
        }
        // SAFETY: RAM, with interrupts masked, and the CPU stopped: nothing runs from it until this
        // returns.
        unsafe { gdb::write_code(address, data) };
        true
    }

    fn breakpoint(&self, kind: usize) -> Option<&'static [u8]> {
        gdb::breakpoint_instruction(kind)
    }

    fn set_pc(&mut self, pc: usize) {
        self.frame[gdb::PC] = pc as u32;
    }

    fn hardware_step(&mut self, on: bool) -> bool {
        gdb::hardware_step(self.frame, on)
    }

    fn next_pcs(&mut self) -> [Option<(usize, usize)>; 2] {
        let frame: &[u32] = self.frame;
        gdb::next_pcs(frame, |address| {
            let mut word = [0; 4];
            let address = address as usize;
            in_ram(address, 4).then(|| {
                for (offset, byte) in word.iter_mut().enumerate() {
                    // SAFETY: RAM, as above.
                    *byte = unsafe { ((address + offset) as *const u8).read_volatile() };
                }
                u32::from_le_bytes(word)
            })
        })
    }
}

/// Where a port's trap path stops, with the registers at `frame` in GDB's order for the arch, which
/// it restores from there when this returns.
///
/// # Safety
/// With interrupts masked, from the trap path, with `frame` as many words as the arch's layout has.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hermes_gdbstub_trap(frame: *mut u32) {
    // SAFETY: the trap path's frame, as the caller promises, which nothing else touches until this returns.
    let frame = unsafe { core::slice::from_raw_parts_mut(frame, gdb::FRAME_WORDS) };
    gdb::entered(frame);
    let mut before = [0; gdb::FRAME_WORDS];
    before.copy_from_slice(frame);
    let stub = &raw mut STUB;
    // SAFETY: see `STUB`.
    unsafe { (*stub).trap(&mut Stopped { frame }, &mut Serial) };
    gdb::leaving(frame, &before);
}

/// Stops in the stub, as a breakpoint GDB had set would, and goes on after it.
pub fn breakpoint() {
    gdb::breakpoint();
}

fn init() -> Result<(), i32> {
    UART.init();
    // Turned on, as a PL011 needs to receive, and its interrupt then left off: this polls.
    UART.rx_interrupt(true);
    UART.rx_interrupt(false);
    #[cfg(CONFIG_GDBSTUB_ENTER_IMMEDIATELY)]
    breakpoint();
    Ok(())
}

hermes_kcore::sys_init!(init, PreKernel2, 0);
