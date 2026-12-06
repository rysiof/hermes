//! The SD Host Controller standard, on PCI or at an address of its own, moving data by programmed I/O: no
//! DMA and no interrupts, so this polls. Zephyr's equivalent is `sdhc_standard_core` for the controller,
//! and on Xilinx's SoCs, whose SDHCI is Arasan's, `xlnx_sdhc`, which is this at the devicetree's address.

#[cfg(CONFIG_STORAGE_SDHCI)]
use super::pci;
#[cfg(CONFIG_STORAGE_SDHCI)]
use hermes_dt::labels::sdhci as node;
use hermes_kcore::storage::SECTOR_SIZE;
use hermes_kcore::storage::StorageError;
use hermes_kcore::storage::sdmmc::{Response, SdHost};

const BLOCK_SIZE: usize = 0x04;
const BLOCK_COUNT: usize = 0x06;
const ARGUMENT: usize = 0x08;
const TRANSFER_MODE: usize = 0x0c;
const COMMAND: usize = 0x0e;
const RESPONSE: usize = 0x10;
const DATA_PORT: usize = 0x20;
const PRESENT_STATE: usize = 0x24;
const POWER_CONTROL: usize = 0x29;
const CLOCK_CONTROL: usize = 0x2c;
const TIMEOUT_CONTROL: usize = 0x2e;
const SOFTWARE_RESET: usize = 0x2f;
const NORMAL_STATUS: usize = 0x30;
const ERROR_STATUS: usize = 0x32;
const NORMAL_ENABLE: usize = 0x34;
const ERROR_ENABLE: usize = 0x36;
const CAPABILITIES: usize = 0x40;

const STATE_COMMAND_INHIBIT: u32 = 1 << 0;
const STATE_DATA_INHIBIT: u32 = 1 << 1;
const STATE_CARD_INSERTED: u32 = 1 << 16;
const POWER_3V3_ON: u8 = 0b0000_1111;
const CLOCK_INTERNAL_ENABLE: u16 = 1 << 0;
const CLOCK_STABLE: u16 = 1 << 1;
const CLOCK_CARD_ENABLE: u16 = 1 << 2;
const RESET_ALL: u8 = 1 << 0;
const RESET_COMMAND: u8 = 1 << 1;
const RESET_DATA: u8 = 1 << 2;
const STATUS_COMMAND_DONE: u16 = 1 << 0;
const STATUS_TRANSFER_DONE: u16 = 1 << 1;
const STATUS_WRITE_READY: u16 = 1 << 4;
const STATUS_READ_READY: u16 = 1 << 5;
const STATUS_ERROR: u16 = 1 << 15;
const ERROR_COMMAND_TIMEOUT: u16 = 1 << 0;
const COMMAND_HAS_DATA: u16 = 1 << 5;
const COMMAND_CHECK_INDEX: u16 = 1 << 4;
const COMMAND_CHECK_CRC: u16 = 1 << 3;
const RESPONSE_LONG: u16 = 0b01;
const RESPONSE_SHORT: u16 = 0b10;
const RESPONSE_SHORT_BUSY: u16 = 0b11;
const MODE_READ: u16 = 1 << 4;
const MAX_DATA_TIMEOUT: u8 = 0x0e;
const IDENTIFY_CLOCK_HZ: u32 = 400_000;
/// A clock the standard doesn't say the base of is taken to be this.
const DEFAULT_BASE_CLOCK_HZ: u32 = 50_000_000;
const POLLS: usize = 20_000_000;

/// The host controller, once found on the PCI bus.
pub struct Sdhci {
    base: usize,
}

impl Sdhci {
    /// The controller whose registers are at `base`, mapped as device memory: one of a SoC's own.
    #[cfg(CONFIG_XLNX_SDHC)]
    pub fn at(base: usize) -> Self {
        Self { base }
    }

    /// Finds the controller the devicetree describes. `None` means it isn't on the bus.
    #[cfg(CONFIG_STORAGE_SDHCI)]
    pub fn find() -> Option<Self> {
        let device = pci::find(node::VENDOR_ID as u16, node::DEVICE_ID as u16)?;
        Some(Self {
            base: device.map_bar0(node::BAR_ADDRESS as usize),
        })
    }

    fn read8(&self, register: usize) -> u8 {
        // SAFETY: a register of the controller, mapped by `find` in device memory, or by the devicetree's
        // memory map for `at`.
        unsafe { ((self.base + register) as *const u8).read_volatile() }
    }

    fn write8(&self, register: usize, value: u8) {
        // SAFETY: as in `read8`.
        unsafe { ((self.base + register) as *mut u8).write_volatile(value) }
    }

    fn read16(&self, register: usize) -> u16 {
        // SAFETY: as in `read8`.
        unsafe { ((self.base + register) as *const u16).read_volatile() }
    }

    fn write16(&self, register: usize, value: u16) {
        // SAFETY: as in `read8`.
        unsafe { ((self.base + register) as *mut u16).write_volatile(value) }
    }

    fn read32(&self, register: usize) -> u32 {
        // SAFETY: as in `read8`.
        unsafe { ((self.base + register) as *const u32).read_volatile() }
    }

    fn write32(&self, register: usize, value: u32) {
        // SAFETY: as in `read8`.
        unsafe { ((self.base + register) as *mut u32).write_volatile(value) }
    }

    fn reset(&self, what: u8) -> Result<(), StorageError> {
        self.write8(SOFTWARE_RESET, what);
        for _ in 0..POLLS {
            if self.read8(SOFTWARE_RESET) & what == 0 {
                return Ok(());
            }
        }
        Err(StorageError::Timeout)
    }

    fn set_divided_clock(&self, hz: u32) -> Result<(), StorageError> {
        let base_mhz = self.read32(CAPABILITIES) >> 8 & 0xff;
        let base = if base_mhz == 0 {
            DEFAULT_BASE_CLOCK_HZ
        } else {
            base_mhz * 1_000_000
        };
        // Dividers are powers of two, with zero for undivided.
        let mut divider = 1u32;
        while base / divider > hz && divider < 256 {
            divider *= 2;
        }
        let field = (if divider == 1 { 0 } else { divider / 2 } as u16) << 8;
        self.write16(CLOCK_CONTROL, 0);
        self.write16(CLOCK_CONTROL, field | CLOCK_INTERNAL_ENABLE);
        for _ in 0..POLLS {
            if self.read16(CLOCK_CONTROL) & CLOCK_STABLE != 0 {
                self.write16(CLOCK_CONTROL, field | CLOCK_INTERNAL_ENABLE | CLOCK_CARD_ENABLE);
                return Ok(());
            }
        }
        Err(StorageError::Timeout)
    }

    fn wait_not_inhibited(&self, mask: u32) -> Result<(), StorageError> {
        for _ in 0..POLLS {
            if self.read32(PRESENT_STATE) & mask == 0 {
                return Ok(());
            }
        }
        Err(StorageError::Timeout)
    }

    /// Waits for a status bit, returning an error if the controller reports one instead.
    fn wait_status(&self, bit: u16) -> Result<(), StorageError> {
        for _ in 0..POLLS {
            let status = self.read16(NORMAL_STATUS);
            if status & STATUS_ERROR != 0 {
                let error = self.read16(ERROR_STATUS);
                self.write16(ERROR_STATUS, error);
                self.write16(NORMAL_STATUS, status);
                // Lines stay blocked after an error until they're reset.
                self.reset(RESET_COMMAND)?;
                self.reset(RESET_DATA)?;
                return Err(if error & ERROR_COMMAND_TIMEOUT != 0 {
                    StorageError::Timeout
                } else {
                    StorageError::Device
                });
            }
            if status & bit != 0 {
                self.write16(NORMAL_STATUS, bit);
                return Ok(());
            }
        }
        Err(StorageError::Timeout)
    }

    fn start(&self, index: u8, argument: u32, response: Response, data: bool) -> Result<(), StorageError> {
        let inhibit = if data || response == Response::ShortBusy {
            STATE_COMMAND_INHIBIT | STATE_DATA_INHIBIT
        } else {
            STATE_COMMAND_INHIBIT
        };
        self.wait_not_inhibited(inhibit)?;
        self.write16(NORMAL_STATUS, 0xffff);
        self.write16(ERROR_STATUS, 0xffff);
        let flags = match response {
            Response::None => 0,
            Response::Short => RESPONSE_SHORT | COMMAND_CHECK_CRC | COMMAND_CHECK_INDEX,
            Response::ShortBusy => RESPONSE_SHORT_BUSY | COMMAND_CHECK_CRC | COMMAND_CHECK_INDEX,
            Response::ShortNoCrc => RESPONSE_SHORT,
            Response::Long => RESPONSE_LONG | COMMAND_CHECK_CRC,
        };
        self.write32(ARGUMENT, argument);
        self.write16(
            COMMAND,
            u16::from(index) << 8 | flags | if data { COMMAND_HAS_DATA } else { 0 },
        );
        self.wait_status(STATUS_COMMAND_DONE)
    }
}

impl SdHost for Sdhci {
    fn card_present(&mut self) -> bool {
        self.read32(PRESENT_STATE) & STATE_CARD_INSERTED != 0
    }

    fn init(&mut self) -> Result<(), StorageError> {
        self.reset(RESET_ALL)?;
        self.write8(POWER_CONTROL, POWER_3V3_ON);
        self.write8(TIMEOUT_CONTROL, MAX_DATA_TIMEOUT);
        // Status has to be enabled to show, though it's polled rather than interrupting.
        self.write16(NORMAL_ENABLE, 0xffff);
        self.write16(ERROR_ENABLE, 0xffff);
        self.set_divided_clock(IDENTIFY_CLOCK_HZ)
    }

    fn set_clock(&mut self, hz: u32) -> Result<(), StorageError> {
        self.set_divided_clock(hz)
    }

    fn command(&mut self, index: u8, argument: u32, response: Response) -> Result<[u32; 4], StorageError> {
        self.write16(TRANSFER_MODE, 0);
        self.start(index, argument, response, false)?;
        if response == Response::ShortBusy {
            self.wait_not_inhibited(STATE_DATA_INHIBIT)?;
        }
        let raw = [0, 4, 8, 12].map(|at| self.read32(RESPONSE + at));
        Ok(if response == Response::Long {
            // The controller leaves out the checksum byte, so everything sits 8 bits low.
            [
                raw[0] << 8,
                raw[1] << 8 | raw[0] >> 24,
                raw[2] << 8 | raw[1] >> 24,
                raw[3] << 8 | raw[2] >> 24,
            ]
        } else {
            [raw[0], 0, 0, 0]
        })
    }

    fn read_block(&mut self, index: u8, argument: u32, buffer: &mut [u8]) -> Result<u32, StorageError> {
        if buffer.len() != SECTOR_SIZE {
            return Err(StorageError::Misaligned);
        }
        self.write16(BLOCK_SIZE, SECTOR_SIZE as u16);
        self.write16(BLOCK_COUNT, 1);
        self.write16(TRANSFER_MODE, MODE_READ);
        self.start(index, argument, Response::Short, true)?;
        let status = self.read32(RESPONSE);
        self.wait_status(STATUS_READ_READY)?;
        for word in buffer.as_chunks_mut::<4>().0 {
            *word = self.read32(DATA_PORT).to_le_bytes();
        }
        self.wait_status(STATUS_TRANSFER_DONE)?;
        Ok(status)
    }

    fn write_block(&mut self, index: u8, argument: u32, data: &[u8]) -> Result<u32, StorageError> {
        if data.len() != SECTOR_SIZE {
            return Err(StorageError::Misaligned);
        }
        self.write16(BLOCK_SIZE, SECTOR_SIZE as u16);
        self.write16(BLOCK_COUNT, 1);
        self.write16(TRANSFER_MODE, 0);
        self.start(index, argument, Response::Short, true)?;
        let status = self.read32(RESPONSE);
        self.wait_status(STATUS_WRITE_READY)?;
        for word in data.as_chunks::<4>().0 {
            self.write32(DATA_PORT, u32::from_le_bytes(*word));
        }
        self.wait_status(STATUS_TRANSFER_DONE)?;
        Ok(status)
    }
}
