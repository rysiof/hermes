//! Semihosting, as Zephyr's `include/zephyr/arch/common/semihost.h` has it: calls on the host, which a
//! debugger or an emulator answers, for its files and its console. Optional: `CONFIG_SEMIHOST`, which
//! needs a port that has the trap, `ARCH_HAS_SEMIHOST`, and QEMU run with `-semihosting-config
//! enable=on,target=native`. Without anything to answer, the trap is a fault.
//!
//! ```ignore
//! let fd = semihost::open(c"out.txt", semihost::OpenMode::W)?;   // relative to QEMU's own directory
//! semihost::write(fd, b"hello")?;
//! semihost::seek(fd, 0)?;
//! semihost::close(fd)?;
//! ```
//!
//! [`exec`] is the trap, which each port has as `semihost_exec`; the rest are Zephyr's wrappers of it.
//! They answer as Arm's semihosting does, which is what Xtensa's port makes of its own simulator's
//! calls. [`read`] answers what was read, where Zephyr's answers what wasn't, on a short read.

use core::ffi::CStr;

/// A call, by Arm's numbers, which every port takes.
#[repr(usize)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Instr {
    Open = 0x01,
    Close = 0x02,
    WriteC = 0x03,
    Write0 = 0x04,
    Write = 0x05,
    Read = 0x06,
    ReadC = 0x07,
    IsError = 0x08,
    IsTty = 0x09,
    Seek = 0x0a,
    Flen = 0x0c,
    TmpNam = 0x0d,
    Remove = 0x0e,
    Rename = 0x0f,
    Clock = 0x10,
    Time = 0x11,
    System = 0x12,
    Errno = 0x13,
    GetCmdline = 0x15,
    HeapInfo = 0x16,
    Elapsed = 0x30,
    TickFreq = 0x31,
}

/// How [`open`] opens, as C's `fopen` has it: `r`, `r+`, `w`, `w+`, `a` and `a+`, each also binary.
#[repr(usize)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenMode {
    R = 0,
    RB = 1,
    RPlus = 2,
    RPlusB = 3,
    W = 4,
    WB = 5,
    WPlus = 6,
    WPlusB = 7,
    A = 8,
    AB = 9,
    APlus = 10,
    APlusB = 11,
}

/// What a call can come to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// The host said no, with its `errno` for it, or -1 where it has none to give.
    Host(isize),
    /// A read found nothing more in the file.
    EndOfFile,
}

/// A file the host opened, by its number on the host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fd(pub isize);

/// Zephyr's `semihost_exec`: `instr` on a block of register-sized words, and what the host answered.
///
/// # Safety
///
/// `args` is the block `instr` reads, as Arm's semihosting describes it, and the host may write
/// whatever that names: the buffer of a read, the name of a temporary file.
pub unsafe fn exec(instr: Instr, args: *mut usize) -> isize {
    // SAFETY: the caller's.
    unsafe { hermes_arch::semihost_exec(instr as usize, args) }
}

fn call(instr: Instr, args: &mut [usize]) -> isize {
    // SAFETY: the wrappers give each call the words it reads, and what those point to is theirs
    // for the call, as the borrows they're made from say.
    unsafe { exec(instr, args.as_mut_ptr()) }
}

/// What went wrong with the last call, by the host.
fn host_error() -> Error {
    // SAFETY: SYS_ERRNO reads nothing.
    let errno = unsafe { exec(Instr::Errno, core::ptr::null_mut()) };
    Error::Host(if errno > 0 { errno } else { -1 })
}

fn status(answer: isize) -> Result<usize, Error> {
    if answer < 0 {
        Err(host_error())
    } else {
        Ok(answer as usize)
    }
}

/// A byte from the host's console, waiting for it: Zephyr's `semihost_poll_in`.
pub fn poll_in() -> u8 {
    // SAFETY: SYS_READC reads nothing.
    unsafe { exec(Instr::ReadC, core::ptr::null_mut()) as u8 }
}

/// A byte to the host's console: Zephyr's `semihost_poll_out`.
pub fn poll_out(byte: u8) {
    let mut byte = byte;
    // SAFETY: SYS_WRITEC reads the byte its argument points to, which is there.
    unsafe { exec(Instr::WriteC, (&raw mut byte).cast()) };
}

/// Opens `path` on the host, relative to the directory it runs in: Zephyr's `semihost_open`. `:tt` is
/// the host's console, its input for `R` and its output for `W`.
pub fn open(path: &CStr, mode: OpenMode) -> Result<Fd, Error> {
    let answer = call(
        Instr::Open,
        &mut [path.as_ptr() as usize, mode as usize, path.count_bytes()],
    );
    status(answer).map(|fd| Fd(fd as isize))
}

/// Zephyr's `semihost_close`.
pub fn close(fd: Fd) -> Result<(), Error> {
    status(call(Instr::Close, &mut [fd.0 as usize])).map(drop)
}

/// The file's length in bytes: Zephyr's `semihost_flen`.
pub fn flen(fd: Fd) -> Result<usize, Error> {
    status(call(Instr::Flen, &mut [fd.0 as usize]))
}

/// Moves to `offset` bytes from the start: Zephyr's `semihost_seek`.
pub fn seek(fd: Fd, offset: usize) -> Result<(), Error> {
    status(call(Instr::Seek, &mut [fd.0 as usize, offset])).map(drop)
}

/// Reads into `buf`, and answers how much it filled, which is less only at the end of the file:
/// Zephyr's `semihost_read`. Nothing at all to read is [`Error::EndOfFile`].
pub fn read(fd: Fd, buf: &mut [u8]) -> Result<usize, Error> {
    let len = buf.len();
    let left = call(Instr::Read, &mut [fd.0 as usize, buf.as_mut_ptr() as usize, len]);
    match left {
        _ if left < 0 || left as usize > len => Err(host_error()),
        _ if left as usize == len && len != 0 => Err(Error::EndOfFile),
        _ => Ok(len - left as usize),
    }
}

/// Writes all of `buf`: Zephyr's `semihost_write`. The host answers what it didn't write, and any of
/// that is an error.
pub fn write(fd: Fd, buf: &[u8]) -> Result<(), Error> {
    let left = call(Instr::Write, &mut [fd.0 as usize, buf.as_ptr() as usize, buf.len()]);
    if left == 0 { Ok(()) } else { Err(host_error()) }
}
