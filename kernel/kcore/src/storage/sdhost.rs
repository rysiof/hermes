//! Broadcom's BCM2835 SDHost, `brcm,bcm2835-sdhost`, as Zephyr's `sdhc_bcm2835_sdhost`: the Raspberry Pi's
//! own SD controller beside its SDHCI, not SDHCI at all. A command is SDARG then SDCMD with its NEW flag, and
//! done when the flag clears; a block goes through a FIFO of 16 words, paced by the fill level SDEDM
//! reports. Polled. The card's protocol is [`sdmmc`](super::sdmmc)'s, as for any [`SdHost`].

use super::sdmmc::{Response, SdHost};
use super::{SECTOR_SIZE, StorageError};
use crate::regs::Regs;

pub const SDCMD: usize = 0x00;
pub const SDARG: usize = 0x04;
pub const SDTOUT: usize = 0x08;
pub const SDCDIV: usize = 0x0c;
pub const SDRSP0: usize = 0x10;
pub const SDHSTS: usize = 0x20;
pub const SDVDD: usize = 0x30;
pub const SDEDM: usize = 0x34;
pub const SDHCFG: usize = 0x38;
pub const SDHBCT: usize = 0x3c;
pub const SDDATA: usize = 0x40;
pub const SDHBLC: usize = 0x50;

pub const SDCMD_NEW: u32 = 0x8000;
pub const SDCMD_FAIL: u32 = 0x4000;
pub const SDCMD_BUSYWAIT: u32 = 0x800;
pub const SDCMD_NO_RESPONSE: u32 = 0x400;
pub const SDCMD_LONG_RESPONSE: u32 = 0x200;
pub const SDCMD_WRITE: u32 = 0x80;
pub const SDCMD_READ: u32 = 0x40;

pub const SDHSTS_BUSY: u32 = 0x400;
pub const SDHSTS_CMD_TIME_OUT: u32 = 0x40;
pub const SDHSTS_CRC16_ERROR: u32 = 0x20;
pub const SDHSTS_CRC7_ERROR: u32 = 0x10;
pub const SDHSTS_FIFO_ERROR: u32 = 0x08;
/// Everything that's cleared by writing it, and the data errors among them.
const SDHSTS_CLEAR: u32 = 0x7f8;
const SDHSTS_DATA_ERRORS: u32 = 0x80 | SDHSTS_CRC16_ERROR | SDHSTS_FIFO_ERROR;

/// Busy signalling reported in SDHSTS, which is how a busy wait is seen to end: not its interrupt, which
/// isn't connected.
const SDHCFG_BUSY_IRPT_EN: u32 = 1 << 10;
/// Four data lines on the card's side, and the controller's own way round, as the firmware leaves it.
const SDHCFG_WIDE_INT_BUS: u32 = 1 << 1;
const SDHCFG_SLOW_CARD: u32 = 1 << 3;
/// Words in the FIFO, as SDEDM counts them.
pub const FIFO_WORDS: u32 = 16;
const SDEDM_FIFO_SHIFT: u32 = 4;
const SDEDM_FIFO_MASK: u32 = 0x1f;
/// The data state machine, which is back in data mode once a block's done.
pub const SDEDM_FSM_MASK: u32 = 0xf;
pub const SDEDM_FSM_DATAMODE: u32 = 0x1;
const SDCDIV_MAX: u32 = 0x7ff;
/// How many times to look before giving up.
const POLLS: usize = 1_000_000;

/// The controller, with its core clock in hertz, which the card's divides.
pub struct Sdhost<R: Regs> {
    regs: R,
    clock: u32,
}

impl<R: Regs> Sdhost<R> {
    pub const fn new(regs: R, clock: u32) -> Self {
        Self { regs, clock }
    }

    /// The divider for a card clock at or below `hz`: the core clock over cdiv + 2.
    pub fn divider(clock: u32, hz: u32) -> u32 {
        clock.div_ceil(hz.max(1)).saturating_sub(2).min(SDCDIV_MAX)
    }

    fn clear(&mut self) {
        self.regs.write(SDHSTS, SDHSTS_CLEAR);
    }

    /// Waits for SDCMD's NEW flag to clear, which is the command done, and says how it went.
    fn wait_command(&mut self) -> Result<(), StorageError> {
        for _ in 0..POLLS {
            let command = self.regs.read(SDCMD);
            if command & SDCMD_NEW == 0 {
                if command & SDCMD_FAIL != 0 {
                    let status = self.regs.read(SDHSTS);
                    self.clear();
                    return Err(if status & SDHSTS_CMD_TIME_OUT != 0 {
                        StorageError::Timeout
                    } else {
                        StorageError::Device
                    });
                }
                return Ok(());
            }
        }
        Err(StorageError::Timeout)
    }

    fn wait_idle(&mut self) -> Result<(), StorageError> {
        for _ in 0..POLLS {
            if self.regs.read(SDCMD) & SDCMD_NEW == 0 {
                return Ok(());
            }
        }
        Err(StorageError::Timeout)
    }

    fn start(&mut self, index: u8, argument: u32, response: Response, flags: u32) -> Result<(), StorageError> {
        // One at a time: what's under way has to finish first, however it went, which was told then.
        self.wait_idle()?;
        self.clear();
        let kind = match response {
            Response::None => SDCMD_NO_RESPONSE,
            Response::Long => SDCMD_LONG_RESPONSE,
            Response::ShortBusy => SDCMD_BUSYWAIT,
            Response::Short | Response::ShortNoCrc => 0,
        };
        self.regs.write(SDARG, argument);
        self.regs
            .write(SDCMD, SDCMD_NEW | kind | flags | u32::from(index & 0x3f));
        self.wait_command()?;
        let status = self.regs.read(SDHSTS);
        // An answer with no CRC to check, as the operating conditions' isn't, has a CRC error regardless.
        let crc = if response == Response::ShortNoCrc {
            0
        } else {
            SDHSTS_CRC7_ERROR
        };
        if status & crc != 0 {
            self.clear();
            return Err(StorageError::Device);
        }
        if response == Response::ShortBusy {
            self.wait_status(SDHSTS_BUSY)?;
        }
        Ok(())
    }

    fn wait_status(&mut self, bit: u32) -> Result<(), StorageError> {
        for _ in 0..POLLS {
            let status = self.regs.read(SDHSTS);
            if status & bit != 0 {
                self.regs.write(SDHSTS, bit);
                return Ok(());
            }
        }
        Err(StorageError::Timeout)
    }

    fn fifo_words(&mut self) -> u32 {
        self.regs.read(SDEDM) >> SDEDM_FIFO_SHIFT & SDEDM_FIFO_MASK
    }

    /// Fails with what SDHSTS says went wrong with the data, if anything did.
    fn data_errors(&mut self) -> Result<(), StorageError> {
        let status = self.regs.read(SDHSTS);
        if status & SDHSTS_DATA_ERRORS != 0 {
            self.clear();
            return Err(StorageError::Device);
        }
        Ok(())
    }

    fn set_length(&mut self, bytes: usize) {
        self.regs.write(SDHBCT, bytes as u32);
        self.regs.write(SDHBLC, 1);
    }
}

impl<R: Regs> SdHost for Sdhost<R> {
    fn card_present(&mut self) -> bool {
        // There's no card detect: a slot that's empty says so by not answering.
        true
    }

    fn init(&mut self) -> Result<(), StorageError> {
        self.regs.write(SDVDD, 0);
        self.regs.write(SDCMD, 0);
        self.regs.write(SDARG, 0);
        self.regs.write(SDTOUT, 0xf0_0000);
        self.regs.write(SDHBCT, 0);
        self.regs.write(SDHBLC, 0);
        self.clear();
        self.regs
            .write(SDHCFG, SDHCFG_BUSY_IRPT_EN | SDHCFG_WIDE_INT_BUS | SDHCFG_SLOW_CARD);
        self.regs.write(SDVDD, 1);
        self.set_clock(400_000)
    }

    fn set_clock(&mut self, hz: u32) -> Result<(), StorageError> {
        self.regs.write(SDCDIV, Self::divider(self.clock, hz));
        Ok(())
    }

    fn command(&mut self, index: u8, argument: u32, response: Response) -> Result<[u32; 4], StorageError> {
        self.start(index, argument, response, 0)?;
        let raw = [0, 4, 8, 12].map(|at| self.regs.read(SDRSP0 + at));
        Ok(if response == Response::Long {
            // All 128 bits, checksum byte and all, which sdmmc wants as zero.
            [raw[0] & !0xff, raw[1], raw[2], raw[3]]
        } else {
            [raw[0], 0, 0, 0]
        })
    }

    fn read_block(&mut self, index: u8, argument: u32, buffer: &mut [u8]) -> Result<u32, StorageError> {
        if buffer.len() != SECTOR_SIZE {
            return Err(StorageError::Misaligned);
        }
        self.set_length(SECTOR_SIZE);
        self.start(index, argument, Response::Short, SDCMD_READ)?;
        let status = self.regs.read(SDRSP0);
        for word in buffer.as_chunks_mut::<4>().0 {
            let mut waited = 0;
            while self.fifo_words() == 0 {
                self.data_errors()?;
                waited += 1;
                if waited == POLLS {
                    return Err(StorageError::Timeout);
                }
            }
            *word = self.regs.read(SDDATA).to_le_bytes();
        }
        self.data_errors()?;
        Ok(status)
    }

    fn write_block(&mut self, index: u8, argument: u32, data: &[u8]) -> Result<u32, StorageError> {
        if data.len() != SECTOR_SIZE {
            return Err(StorageError::Misaligned);
        }
        self.set_length(SECTOR_SIZE);
        self.start(index, argument, Response::Short, SDCMD_WRITE)?;
        let status = self.regs.read(SDRSP0);
        for word in data.as_chunks::<4>().0 {
            let mut waited = 0;
            while self.fifo_words() >= FIFO_WORDS {
                self.data_errors()?;
                waited += 1;
                if waited == POLLS {
                    return Err(StorageError::Timeout);
                }
            }
            self.regs.write(SDDATA, u32::from_le_bytes(*word));
        }
        // Until the last of it has gone to the card.
        let mut waited = 0;
        while self.fifo_words() != 0 || self.regs.read(SDEDM) & SDEDM_FSM_MASK != SDEDM_FSM_DATAMODE {
            self.data_errors()?;
            waited += 1;
            if waited == POLLS {
                return Err(StorageError::Timeout);
            }
        }
        self.data_errors()?;
        Ok(status)
    }
}

#[cfg(test)]
#[path = "sdhost_tests.rs"]
mod tests;
