//! One-time programmable memory, as Zephyr's `otp` class has it. The one here is SiFive's, on the FU540: its
//! fuses are words, and a bit at a time is programmed by moving control lines by hand.

use crate::regs::Regs;

/// Why an OTP request failed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum OtpError {
    OutOfRange,
    /// Not on a word, or not a whole number of them, which is all this part can do.
    NotAligned,
    /// What's there doesn't read back as what was to go there, as bits can only be programmed the once.
    NotProgrammable,
    Busy,
}

/// OTP memory. A device of this class has `&'static dyn Otp` as its `api`.
pub trait Otp: Sync {
    fn size(&self) -> usize;
    fn read(&self, offset: usize, out: &mut [u8]) -> Result<(), OtpError>;
    fn program(&self, offset: usize, data: &[u8]) -> Result<(), OtpError>;
}

const PA: usize = 0x00;
const PAIO: usize = 0x04;
const PAS: usize = 0x08;
const PCE: usize = 0x0c;
const PDIN: usize = 0x14;
const PDOUT: usize = 0x18;
const PDSTB: usize = 0x1c;
const PPROG: usize = 0x20;
const PTRIM: usize = 0x34;
const PWE: usize = 0x38;
const ENABLE: u32 = 1;
const DISABLE: u32 = 0;
const WORD: usize = 4;
const WORDS: usize = 4096;
const BITS: u32 = 32;

/// Where it keeps a serial number, and just after that, the inverse of it.
pub const SERIAL_WORD: usize = 0xfc;

pub struct SifiveOtp<R> {
    regs: R,
}

impl<R: Regs> SifiveOtp<R> {
    pub const fn new(regs: R) -> Self {
        Self { regs }
    }

    pub fn regs(&mut self) -> &mut R {
        &mut self.regs
    }

    pub const fn size() -> usize {
        WORDS * WORD
    }

    fn power(&mut self, on: bool) {
        let value = if on { ENABLE } else { DISABLE };
        self.regs.write(PCE, value);
        self.regs.write(PDSTB, value);
        self.regs.write(PTRIM, value);
    }

    fn read_word(&mut self, word: usize) -> u32 {
        self.regs.write(PA, word as u32);
        self.regs.read(PDOUT)
    }

    fn program_word(&mut self, word: usize, value: u32) {
        self.regs.write(PA, word as u32);
        self.regs.write(PAS, 0);
        self.regs.write(PPROG, ENABLE);
        for bit in 0..BITS {
            self.regs.write(PAIO, bit);
            self.regs.write(PDIN, value >> bit & 1);
            self.regs.write(PWE, ENABLE);
            self.regs.write(PWE, DISABLE);
        }
        self.regs.write(PPROG, DISABLE);
    }

    pub fn read(&mut self, offset: usize, out: &mut [u8]) -> Result<(), OtpError> {
        check(offset, out.len())?;
        self.power(true);
        let (chunks, _) = out.as_chunks_mut::<WORD>();
        for (index, chunk) in chunks.iter_mut().enumerate() {
            *chunk = self.read_word(offset / WORD + index).to_le_bytes();
        }
        self.power(false);
        Ok(())
    }

    /// Goes on past a word that refuses it, as there's no taking back the ones that worked anyway.
    pub fn program(&mut self, offset: usize, data: &[u8]) -> Result<(), OtpError> {
        check(offset, data.len())?;
        self.power(true);
        let mut result = Ok(());
        let (chunks, _) = data.as_chunks::<WORD>();
        for (index, chunk) in chunks.iter().enumerate() {
            let word = offset / WORD + index;
            let value = u32::from_le_bytes(*chunk);
            if self.read_word(word) == value {
                continue;
            }
            self.program_word(word, value);
            if self.read_word(word) != value {
                result = Err(OtpError::NotProgrammable);
            }
        }
        self.power(false);
        result
    }
}

fn check(offset: usize, length: usize) -> Result<(), OtpError> {
    if !offset.is_multiple_of(WORD) || !length.is_multiple_of(WORD) {
        return Err(OtpError::NotAligned);
    }
    if offset.checked_add(length).is_none_or(|end| end > WORDS * WORD) {
        return Err(OtpError::OutOfRange);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The manual's: a word reads only with it all powered, and a bit programs only once.
    struct Chip {
        fuses: [u32; 8],
        written: [u32; 8],
        pa: usize,
        paio: u32,
        pce: u32,
        pdstb: u32,
        ptrim: u32,
        pdin: u32,
    }

    impl Regs for Chip {
        fn read(&mut self, offset: usize) -> u32 {
            if offset == PDOUT {
                if self.pce & self.pdstb & self.ptrim != 0 {
                    return self.fuses[self.pa];
                }
                return 0xff;
            }
            0
        }

        fn write(&mut self, offset: usize, value: u32) {
            match offset {
                PA => self.pa = value as usize,
                PAIO => self.paio = value,
                PCE => self.pce = value,
                PDSTB => self.pdstb = value,
                PTRIM => self.ptrim = value,
                PDIN => self.pdin = value,
                PWE if value != 0 && self.written[self.pa] & 1 << self.paio == 0 => {
                    self.written[self.pa] |= 1 << self.paio;
                    self.fuses[self.pa] = self.fuses[self.pa] & !(1 << self.paio) | self.pdin << self.paio;
                }
                _ => {}
            }
        }
    }

    fn otp() -> SifiveOtp<Chip> {
        SifiveOtp::new(Chip {
            fuses: [u32::MAX; 8],
            written: [0; 8],
            pa: 0,
            paio: 0,
            pce: 0,
            pdstb: 0,
            ptrim: 0,
            pdin: 0,
        })
    }

    #[test]
    fn a_word_programs_and_reads_back_and_power_is_off_after() {
        let mut otp = otp();
        otp.program(4, &0x1234_5678u32.to_le_bytes()).unwrap();
        let mut out = [0; 8];
        otp.read(0, &mut out).unwrap();
        assert_eq!(out, [0xff, 0xff, 0xff, 0xff, 0x78, 0x56, 0x34, 0x12]);
        assert_eq!(otp.regs.pce, 0);
    }

    #[test]
    fn a_word_programmed_before_cannot_change_and_says_so() {
        let mut otp = otp();
        otp.program(0, &[1, 0, 0, 0]).unwrap();
        assert_eq!(otp.program(0, &[2, 0, 0, 0]), Err(OtpError::NotProgrammable));
        // Asking for what's there is fine, and writes nothing.
        otp.program(0, &[1, 0, 0, 0]).unwrap();
    }

    #[test]
    fn only_whole_words_in_range_are_done() {
        let mut otp = otp();
        assert_eq!(otp.read(1, &mut [0; 4]), Err(OtpError::NotAligned));
        assert_eq!(otp.read(0, &mut [0; 3]), Err(OtpError::NotAligned));
        assert_eq!(otp.read(WORDS * WORD, &mut [0; 4]), Err(OtpError::OutOfRange));
        assert_eq!(otp.program(usize::MAX - 3, &[0; 4]), Err(OtpError::OutOfRange));
    }
}
