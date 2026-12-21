//! Device drivers. Each is compiled only if Kconfig enables it, which by default
//! follows whether the devicetree has an enabled node for it.
//!
//! Drivers sit below the kernel and know nothing about it; the kernel wires them
//! up, because it needs them (console, timer, interrupt controller) to run at all.
#![no_std]

#[cfg(CONFIG_ADC)]
pub mod adc;
#[cfg(CONFIG_I2S)]
pub mod audio;
#[cfg(CONFIG_BBRAM)]
pub mod bbram;
#[cfg(CONFIG_BT_CTLR)]
pub mod bluetooth;
pub mod bus;
#[cfg(CONFIG_CAN)]
pub mod can;
#[cfg(CONFIG_CHARGER)]
pub mod charger;
#[cfg(CONFIG_CLOCK_CONTROL)]
pub mod clock_control;
pub mod counter;
#[cfg(CONFIG_CPU_FREQ)]
pub mod cpu_freq;
#[cfg(CONFIG_CRYPTO)]
pub mod crypto;
#[cfg(CONFIG_DAC)]
pub mod dac;
#[cfg(CONFIG_DISPLAY)]
pub mod display;
#[cfg(CONFIG_DMA)]
pub mod dma;
#[cfg(CONFIG_EEPROM)]
pub mod eeprom;
pub mod entropy;
pub mod ethernet;
#[cfg(CONFIG_QEMU_FWCFG)]
pub mod firmware;
#[cfg(CONFIG_FUEL_GAUGE)]
pub mod fuel_gauge;
#[cfg(CONFIG_GPIO)]
pub mod gpio;
pub mod hwinfo;
#[cfg(CONFIG_I2C)]
pub mod i2c;
#[cfg(CONFIG_IEEE802154)]
pub mod ieee802154;
#[cfg(CONFIG_INPUT)]
pub mod input;
pub mod intc;
#[cfg(CONFIG_LED)]
pub mod led;
#[cfg(CONFIG_MBOX)]
pub mod mbox;
#[cfg(CONFIG_MDIO)]
pub mod mdio;
pub mod memprot;
#[cfg(CONFIG_OTP)]
pub mod otp;
#[cfg(CONFIG_PCIE)]
pub mod pcie;
pub mod power_domain;
#[cfg(CONFIG_PS2)]
pub mod ps2;
pub mod ptp_clock;
#[cfg(CONFIG_PWM)]
pub mod pwm;
#[cfg(CONFIG_QDEC)]
pub mod qdec;
#[cfg(CONFIG_REGULATOR)]
pub mod regulator;
#[cfg(CONFIG_RESET)]
pub mod reset;
pub mod rtc;
#[cfg(CONFIG_SENSOR)]
pub mod sensor;
pub mod serial;
pub mod shared;
pub mod soc;
#[cfg(CONFIG_SPI)]
pub mod spi;
pub mod storage;
#[cfg(CONFIG_SYSCON)]
pub mod syscon;
pub mod timer;
#[cfg(CONFIG_TPM)]
pub mod tpm;
#[cfg(CONFIG_UHC_DRIVER)]
pub mod usb;
#[cfg(CONFIG_VIRTIO)]
pub mod virtio;
#[cfg(CONFIG_VIRTUALIZATION)]
pub mod virtualization;
pub mod watchdog;
