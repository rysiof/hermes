//! The calls the Secure image takes from the Non-secure one.
//!
//! Each is an 8-byte veneer, an SG and a branch, at the table's base plus eight times its number,
//! and every one is `extern "C" fn(u32, u32, u32) -> u64`, so the answer comes back in r0 and r1.

/// The size of each veneer: `sg`, then `b.w`.
pub const VENEER_BYTES: usize = 8;

/// What `Call::Version` answers: "HTZ" and the version of this table.
pub const MAGIC: u64 = 0x4854_5a02;

/// An answer that means the arguments were refused, such as a pointer the caller can't read.
pub const REFUSED: u64 = u64::MAX;
/// An answer that means waiting ran out.
pub const TIMED_OUT: u64 = u64::MAX - 1;

/// The entry points, in the order of the table.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u32)]
pub enum Call {
    /// Answers `MAGIC`.
    Version = 0,
    /// Adds the first argument to a counter in Secure memory, after spinning for the second
    /// argument's number of iterations in between reading and writing it, and answers the sum. Two
    /// calls inside at once would lose one of the additions, and are counted.
    CounterAdd = 1,
    /// Polls the Non-secure word at the first argument, at most the second argument's number of
    /// times, until it isn't zero, and answers how many times it looked, or `TIMED_OUT`. `REFUSED`
    /// if Non-secure state couldn't read that word itself.
    WaitFlag = 2,
    /// Asks that the next fault or security violation from Non-secure state be recorded and
    /// stepped over, rather than stopping the machine.
    ExpectFault = 3,
    /// Answers the fault recorded since the last `ExpectFault`, as `Fault::to_word` packs it,
    /// and forgets it.
    LastFault = 4,
    /// How many times `CounterAdd` found another call already inside.
    Overlaps = 5,
    /// A call to one of PSA's secure services, as `hermes_psa::abi` lays it out: the control word,
    /// then the addresses of the `in` and `out` arrays of `IoVec`. Answers a PSA status.
    Psa = 6,
}

/// The number of entry points.
pub const CALLS: usize = 7;

/// What took a fault from Non-secure state, as the Secure side saw it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FaultKind {
    /// The SAU or the IDAU: a Non-secure access to a Secure address. `status` is SFSR.
    SecureFault,
    /// A bus error, which is how the MPCs refuse here. `status` is the BusFault byte of CFSR.
    BusFault,
    /// A PPC refused an access and raised its interrupt. `status` is SECPPCINTSTAT. There's no address.
    PpcViolation,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Fault {
    pub kind: FaultKind,
    /// The status register the kind names, in 24 bits.
    pub status: u32,
    /// The address, if the hardware knew it, or zero.
    pub address: u32,
}

impl Fault {
    pub const fn to_word(self) -> u64 {
        let kind = match self.kind {
            FaultKind::SecureFault => 1,
            FaultKind::BusFault => 2,
            FaultKind::PpcViolation => 3,
        };
        (self.address as u64) << 32 | ((self.status & 0x00ff_ffff) << 8) as u64 | kind
    }

    /// `None` if nothing was recorded.
    pub const fn from_word(word: u64) -> Option<Self> {
        let kind = match word & 0xff {
            1 => FaultKind::SecureFault,
            2 => FaultKind::BusFault,
            3 => FaultKind::PpcViolation,
            _ => return None,
        };
        Some(Self {
            kind,
            status: (word as u32) >> 8,
            address: (word >> 32) as u32,
        })
    }
}

/// SFSR's bits, of what's reported here.
pub mod sfsr {
    /// An entry into Secure state that wasn't an SG in memory marked Non-secure callable.
    pub const INVEP: u32 = 1 << 0;
    /// A Non-secure access to an address the SAU or IDAU says is Secure.
    pub const AUVIOL: u32 = 1 << 3;
    /// SFAR holds the address.
    pub const SFARVALID: u32 = 1 << 6;
}

/// The BusFault byte of CFSR.
pub mod bfsr {
    pub const PRECISERR: u32 = 1 << 1;
    pub const BFARVALID: u32 = 1 << 7;
}
