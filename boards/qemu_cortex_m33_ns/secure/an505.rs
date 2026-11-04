//! The AN505's own security controllers: the SSE-200's security control registers, the three
//! memory protection controllers in front of the SSRAMs, and the peripheral protection controllers
//! in front of the expansion peripherals.
//!
//! Addresses are from Arm's application note AN505 (the IoT Kit, SSE-200, on the MPS2+), and the
//! layout of the registers from the SSE-200's technical reference manual. Each controller's
//! identification registers are checked here before anything is written to it, and an MPC's size
//! from its own registers, which is how they were confirmed on QEMU's model.

use core::ptr::{read_volatile, write_volatile};

/// The security control registers ("Secure Privilege Control" in AN505), at the Secure alias only.
pub const SECCTL: usize = 0x5008_0000;
const SECRESPCFG: usize = 0x10;
const NSCCFG: usize = 0x14;
const SECPPCINTSTAT: usize = 0x20;
const SECPPCINTCLR: usize = 0x24;
const SECPPCINTEN: usize = 0x28;
const AHBNSPPCEXP0: usize = 0x60;
const APBNSPPCEXP0: usize = 0x80;
/// A refused access is answered with a bus error, not read as zero and ignored.
const SECRESPCFG_BUS_ERROR: u32 = 1;
/// The IDAU says Non-secure callable for 0x1000_0000 to 0x1fff_ffff, which the SAU still has to agree to.
const NSCCFG_CODENSC: u32 = 1;
/// The part numbers in the ID registers: the security controller's and an MPC's.
const SECCTL_PART: u32 = 0x852;
const MPC_PART: u32 = 0x860;

/// The SSE-200's combined interrupt line of every PPC, which stays Secure.
pub const PPC_IRQ: u32 = 10;
/// And of every MPC, which stays Secure too, though unused: an MPC refuses by a bus error here.
pub const MPC_IRQ: u32 = 9;
/// Interrupt lines the NVIC has on this machine.
pub const IRQ_LINES: usize = 124;

const MPC_CTRL: usize = 0x00;
const MPC_BLK_MAX: usize = 0x10;
const MPC_BLK_CFG: usize = 0x14;
const MPC_BLK_IDX: usize = 0x18;
const MPC_BLK_LUT: usize = 0x1c;
const MPC_CTRL_SEC_RESP: u32 = 1 << 4;

/// An MPC: where its registers are, and the Non-secure alias and size of the memory behind it.
pub struct Mpc {
    pub name: &'static str,
    pub regs: usize,
    pub memory: usize,
    pub size: usize,
}

pub const MPCS: [Mpc; 3] = [
    Mpc {
        name: "SSRAM1",
        regs: 0x5800_7000,
        memory: 0x0000_0000,
        size: 0x40_0000,
    },
    Mpc {
        name: "SSRAM2",
        regs: 0x5800_8000,
        memory: 0x2800_0000,
        size: 0x20_0000,
    },
    Mpc {
        name: "SSRAM3",
        regs: 0x5800_9000,
        memory: 0x2820_0000,
        size: 0x20_0000,
    },
];

/// The window the SAU opens for data: both expansion SSRAMs' Non-secure aliases, of which the MPCs
/// say which part is really Non-secure.
pub const SRAM_WINDOW: (usize, usize) = (0x2800_0000, 0x2840_0000);
/// And for peripherals, every Non-secure alias, of which the PPCs say the same.
pub const PERIPHERAL_WINDOW: (usize, usize) = (0x4000_0000, 0x5000_0000);

/// Which PPC an expansion peripheral is behind: its Non-secure address, the bus, and its bit in that
/// PPC's register, from AN505's tables of the APB and AHB expansion PPCs.
#[derive(Clone, Copy)]
pub enum Bus {
    Apb(usize),
    Ahb(usize),
}

pub const PPC_PORTS: [(usize, Bus, u32); 27] = [
    (0x4020_0000, Bus::Apb(1), 5),  // UART0
    (0x4020_1000, Bus::Apb(1), 6),  // UART1
    (0x4020_2000, Bus::Apb(1), 7),  // UART2
    (0x4020_3000, Bus::Apb(1), 8),  // UART3
    (0x4020_4000, Bus::Apb(1), 9),  // UART4
    (0x4020_5000, Bus::Apb(1), 0),  // SPI0
    (0x4020_6000, Bus::Apb(1), 1),  // SPI1
    (0x4020_9000, Bus::Apb(1), 2),  // SPI2
    (0x4020_a000, Bus::Apb(1), 3),  // SPI3
    (0x4020_b000, Bus::Apb(1), 4),  // SPI4
    (0x4020_7000, Bus::Apb(1), 10), // I2C0, touchscreen
    (0x4020_8000, Bus::Apb(1), 11), // I2C1, audio configuration
    (0x4020_c000, Bus::Apb(1), 12), // I2C2, shield 0
    (0x4020_d000, Bus::Apb(1), 13), // I2C3, shield 1
    (0x4030_0000, Bus::Apb(2), 0),  // SCC
    (0x4030_1000, Bus::Apb(2), 1),  // I2S audio
    (0x4030_2000, Bus::Apb(2), 2),  // FPGA I/O
    (0x4100_0000, Bus::Ahb(0), 0),  // VGA
    (0x4010_0000, Bus::Ahb(0), 1),  // GPIO0
    (0x4010_1000, Bus::Ahb(0), 2),  // GPIO1
    (0x4010_2000, Bus::Ahb(0), 3),  // GPIO2
    (0x4010_3000, Bus::Ahb(0), 4),  // GPIO3
    (0x4200_0000, Bus::Ahb(0), 5),  // Ethernet
    (0x4011_0000, Bus::Ahb(1), 0),  // DMA0
    (0x4011_1000, Bus::Ahb(1), 1),  // DMA1
    (0x4011_2000, Bus::Ahb(1), 2),  // DMA2
    (0x4011_3000, Bus::Ahb(1), 3),  // DMA3
];

fn reg(base: usize, offset: usize) -> *mut u32 {
    (base + offset) as *mut u32
}

fn read(base: usize, offset: usize) -> u32 {
    // SAFETY: only called with the controllers' own registers, which are always there.
    unsafe { read_volatile(reg(base, offset)) }
}

fn write(base: usize, offset: usize, value: u32) {
    // SAFETY: as in `read`, from Secure state, before Non-secure state is running.
    unsafe { write_volatile(reg(base, offset), value) }
}

/// The part number in a CoreSight-style block's peripheral ID registers, and whether its component
/// ID is the standard one.
fn part_number(base: usize) -> (u32, bool) {
    let part = read(base, 0xfe0) & 0xff | (read(base, 0xfe4) & 0xf) << 8;
    let cid = (0..4).fold(0, |id, i| id | (read(base, 0xff0 + 4 * i) & 0xff) << (8 * i));
    (part, cid == 0xb105_f00d)
}

pub enum Error {
    /// A controller isn't what AN505 says is there.
    WrongPart { at: usize, part: u32 },
    /// An MPC's registers describe memory of another size.
    WrongSize { mpc: &'static str, size: usize },
    /// Non-secure memory with no MPC in front of it, or not on its blocks.
    NoMpc { base: usize, size: usize },
    /// A Non-secure peripheral with no PPC known for it.
    NoPpc { at: usize },
}

impl core::fmt::Display for Error {
    fn fmt(&self, f: &mut core::fmt::Formatter) -> core::fmt::Result {
        match *self {
            Self::WrongPart { at, part } => write!(f, "part {part:#x} at {at:#x}, not what AN505 has there"),
            Self::WrongSize { mpc, size } => write!(f, "{mpc}'s MPC covers {size:#x} bytes"),
            Self::NoMpc { base, size } => write!(f, "no MPC's blocks are exactly {base:#x}+{size:#x}"),
            Self::NoPpc { at } => write!(f, "no PPC known for {at:#x}"),
        }
    }
}

/// Checks that the security controller and every MPC are what AN505 says, and answers the
/// MPCs' block size.
pub fn identify() -> Result<usize, Error> {
    if part_number(SECCTL) != (SECCTL_PART, true) {
        return Err(Error::WrongPart {
            at: SECCTL,
            part: part_number(SECCTL).0,
        });
    }
    let mut block = 0;
    for mpc in &MPCS {
        let (part, standard) = part_number(mpc.regs);
        if (part, standard) != (MPC_PART, true) {
            return Err(Error::WrongPart { at: mpc.regs, part });
        }
        block = 1 << (read(mpc.regs, MPC_BLK_CFG) + 5);
        let words = read(mpc.regs, MPC_BLK_MAX) as usize + 1;
        if words * 32 * block != mpc.size {
            return Err(Error::WrongSize {
                mpc: mpc.name,
                size: words * 32 * block,
            });
        }
    }
    Ok(block)
}

/// Gives Non-secure state the blocks of `base..base + size`, at its Non-secure alias, and makes
/// every MPC answer a refused access with a bus error. Everything else stays Secure, which is how
/// they reset.
pub fn mpc_open(base: usize, size: usize) -> Result<(), Error> {
    let mpc = MPCS
        .iter()
        .find(|m| base >= m.memory && base + size <= m.memory + m.size)
        .ok_or(Error::NoMpc { base, size })?;
    let block = 1 << (read(mpc.regs, MPC_BLK_CFG) + 5);
    if !(base - mpc.memory).is_multiple_of(block) || !size.is_multiple_of(block) {
        return Err(Error::NoMpc { base, size });
    }
    let first = (base - mpc.memory) / block;
    for index in first..first + size / block {
        // The index moves on by itself after each access to the table, so it's set every time.
        write(mpc.regs, MPC_BLK_IDX, (index / 32) as u32);
        let word = read(mpc.regs, MPC_BLK_LUT);
        write(mpc.regs, MPC_BLK_IDX, (index / 32) as u32);
        write(mpc.regs, MPC_BLK_LUT, word | 1 << (index % 32));
    }
    Ok(())
}

/// QEMU 10.1's MPCs answer with a bus error whether or not this is set, as was found by leaving it
/// out: a real one reads as zero and ignores writes until it is.
pub fn mpc_bus_errors() {
    for mpc in &MPCS {
        write(mpc.regs, MPC_CTRL, read(mpc.regs, MPC_CTRL) | MPC_CTRL_SEC_RESP);
    }
}

/// Gives Non-secure state the expansion peripheral at `address`.
pub fn ppc_open(address: usize) -> Result<(), Error> {
    let &(_, bus, bit) = PPC_PORTS
        .iter()
        .find(|p| p.0 == address)
        .ok_or(Error::NoPpc { at: address })?;
    let offset = match bus {
        Bus::Apb(n) => APBNSPPCEXP0 + 4 * n,
        Bus::Ahb(n) => AHBNSPPCEXP0 + 4 * n,
    };
    write(SECCTL, offset, read(SECCTL, offset) | 1 << bit);
    Ok(())
}

/// The security controller's settings: bus errors for refused accesses, the code region's IDAU
/// attribution as Non-secure callable, and an interrupt from every expansion PPC that refuses one.
pub fn secctl_setup() {
    write(SECCTL, SECRESPCFG, SECRESPCFG_BUS_ERROR);
    write(SECCTL, NSCCFG, NSCCFG_CODENSC);
    // The expansion PPCs' bits: APB 0 to 3 at 4 to 7, AHB 0 to 3 at 20 to 23.
    write(SECCTL, SECPPCINTCLR, u32::MAX);
    write(SECCTL, SECPPCINTEN, 0x00f0_00f0);
}

/// Which PPCs have refused something since last asked, which is then forgotten.
pub fn ppc_take_violations() -> u32 {
    let status = read(SECCTL, SECPPCINTSTAT);
    // On an SSE-200 the bits written are what's cleared. QEMU 10.1's model clears its copy of
    // them, and then drives each PPC's clear line from that copy, so the PPC itself, and its
    // interrupt, stay set for ever. Writing nothing first clears the PPCs while their bits are
    // still set, and a second write lowers their clear lines again, or no PPC would ever say
    // anything after: neither does anything to a real one.
    write(SECCTL, SECPPCINTCLR, 0);
    write(SECCTL, SECPPCINTCLR, 0);
    write(SECCTL, SECPPCINTCLR, status);
    status
}
