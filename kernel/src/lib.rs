//! The Hermes kernel.
#![no_std]

#[cfg(CONFIG_DYNAMIC_THREAD)]
extern crate alloc;

#[cfg(CONFIG_ADC)]
pub mod adc;
#[cfg(CONFIG_I2S)]
pub mod audio;
#[cfg(CONFIG_BBRAM)]
pub mod bbram;
#[cfg(all(CONFIG_BT, CONFIG_BT_CTLR))]
pub mod bluetooth;
pub mod boot;
mod bus;
#[cfg(CONFIG_CACHE_MANAGEMENT)]
pub mod cache;
#[cfg(CONFIG_CAN)]
pub mod can;
#[cfg(CONFIG_CANOPEN)]
pub mod canopen;
#[cfg(CONFIG_CHARGER)]
pub mod charger;
#[cfg(CONFIG_CLOCK_CONTROL)]
pub mod clock_control;
pub mod clocks;
pub mod console;
#[cfg(CONFIG_DEBUG_COREDUMP)]
pub mod coredump;
#[cfg(CONFIG_CPU_FREQ)]
pub mod cpu_freq;
#[cfg(CONFIG_CPU_LOAD)]
pub mod cpu_load;
pub mod crypto;
#[cfg(CONFIG_DAC)]
pub mod dac;
pub mod device;
#[cfg(any(CONFIG_MCUBOOT, CONFIG_BOOTLOADER_MCUBOOT, CONFIG_STREAM_FLASH))]
pub mod dfu;
#[cfg(CONFIG_DISPLAY)]
pub mod display;
#[cfg(CONFIG_DMA)]
pub mod dma;
#[cfg(CONFIG_USERSPACE)]
pub mod domain;
#[cfg(CONFIG_DRONECAN)]
pub mod dronecan;
#[cfg(CONFIG_EEPROM)]
pub mod eeprom;
#[cfg(CONFIG_PWM)]
pub mod esc;
#[cfg(CONFIG_ETHERCAT)]
pub mod ethercat;
#[cfg(any(
    CONFIG_ETH_E1000,
    CONFIG_ETH_E1000E,
    CONFIG_ETH_IGB,
    CONFIG_ETH_XLNX_GEM,
    CONFIG_ETH_SMSC911X
))]
mod ethernet;
#[cfg(CONFIG_FAILSAFE)]
pub mod failsafe;
#[cfg(CONFIG_FLASH_MAP)]
pub mod flash_map;
#[cfg(CONFIG_FILE_SYSTEM)]
pub mod fs;
#[cfg(CONFIG_FUEL_GAUGE)]
pub mod fuel_gauge;
#[cfg(CONFIG_GDBSTUB)]
pub mod gdbstub;
#[cfg(CONFIG_GNSS)]
pub mod gnss;
#[cfg(CONFIG_GPIO)]
pub mod gpio;
#[cfg(CONFIG_GUI)]
pub mod gui;
#[cfg(CONFIG_HAWKBIT)]
pub mod hawkbit;
#[cfg(CONFIG_RISCV_ISA_EXT_H)]
pub mod hyp;
#[cfg(CONFIG_I2C)]
pub mod i2c;
#[cfg(CONFIG_INPUT)]
pub mod input;
#[cfg(CONFIG_USERSPACE)]
pub mod ipc;
#[cfg(CONFIG_IPC_SERVICE)]
pub mod ipc_service;
#[cfg(CONFIG_IPM)]
pub mod ipm;
pub mod irq;
#[cfg(all(CONFIG_CAN, CONFIG_MULTITHREADING))]
pub mod isotp;
#[cfg(CONFIG_IVSHMEM)]
pub mod ivshmem;
#[cfg(CONFIG_J1939)]
pub mod j1939;
pub mod kheap;
#[cfg(CONFIG_LED)]
pub mod led;
#[cfg(CONFIG_FILE_SYSTEM_LITTLEFS)]
pub mod littlefs;
#[cfg(CONFIG_LOADER)]
pub mod loader;
pub mod lock;
#[cfg(CONFIG_LOG)]
pub mod log;
mod log_macros;
#[cfg(CONFIG_LORAWAN)]
pub mod lorawan;
#[cfg(CONFIG_MBOX)]
pub mod mbox;
#[cfg(CONFIG_MCUMGR)]
pub mod mcumgr;
#[cfg(CONFIG_MDIO)]
pub mod mdio;
#[cfg(CONFIG_HEAP)]
pub mod mem;
pub mod mem_blocks;
mod mem_region;
#[cfg(CONFIG_MM)]
pub mod mm;
#[cfg(CONFIG_MODBUS_SERIAL)]
pub mod modbus_serial;
#[cfg(CONFIG_MODEM_MODULES)]
pub mod modem;
#[cfg(CONFIG_NETWORKING)]
pub mod net;
pub mod notify;
#[cfg(CONFIG_NVS)]
pub mod nvs;
#[cfg(CONFIG_OBJ_CORE)]
pub mod obj_core;
pub mod onoff;
#[cfg(CONFIG_OPCUA_SERVER)]
pub mod opcua;
#[cfg(CONFIG_OTP)]
pub mod otp;
#[cfg(CONFIG_MULTITHREADING)]
pub mod p4wq;
#[cfg(CONFIG_PCIE)]
pub mod pcie;
#[cfg(CONFIG_PM)]
pub mod pm;
#[cfg(CONFIG_POLL)]
pub mod poll;
#[cfg(CONFIG_PS2)]
pub mod ps2;
#[cfg(CONFIG_TRUSTED_EXECUTION_NONSECURE)]
pub mod psa;
#[cfg(CONFIG_PTP)]
pub mod ptp;
#[cfg(CONFIG_PTP_CLOCK)]
pub mod ptp_clock;
#[cfg(CONFIG_PWM)]
pub mod pwm;
#[cfg(CONFIG_QDEC)]
pub mod qdec;
pub mod random;
#[cfg(CONFIG_RC_INPUT)]
pub mod rc;
#[cfg(CONFIG_REGULATOR)]
pub mod regulator;
#[cfg(CONFIG_RESET)]
pub mod reset;
#[cfg(CONFIG_RETENTION)]
pub mod retention;
#[cfg(CONFIG_RTIO)]
pub mod rtio;
#[cfg(CONFIG_SEMIHOST)]
pub mod semihost;
#[cfg(CONFIG_SENSOR)]
pub mod sensor;
#[cfg(CONFIG_SETTINGS)]
pub mod settings;
#[cfg(CONFIG_SHELL)]
pub mod shell;
#[cfg(CONFIG_SMP)]
pub mod smp;
#[cfg(CONFIG_SPI)]
pub mod spi;
#[cfg(CONFIG_ARCH_STACKWALK)]
pub mod stackwalk;
#[cfg(CONFIG_STATIC_INIT_GNU)]
mod static_init;
pub mod stats;
mod stats_macros;
#[cfg(CONFIG_STORAGE)]
pub mod storage;
pub mod sync;
#[cfg(CONFIG_USERSPACE)]
mod syscall;
#[cfg(CONFIG_SYSCON)]
pub mod syscon;
#[cfg(CONFIG_TASK_WDT)]
pub mod task_wdt;
#[cfg(CONFIG_TELEMETRY)]
pub mod telemetry;
pub mod test;
#[cfg(CONFIG_MULTITHREADING)]
pub mod thread;
pub mod time;
pub mod timing;
#[cfg(CONFIG_TPM)]
pub mod tpm;
#[cfg(CONFIG_TRACING)]
pub mod tracing;
#[cfg(CONFIG_TRUSTED_EXECUTION_NONSECURE)]
pub mod tz;
#[cfg(CONFIG_UART_INTERRUPT_DRIVEN)]
pub mod uart;
#[cfg(CONFIG_UDS)]
pub mod uds;
#[cfg(CONFIG_USB_HOST_STACK)]
pub mod usb;
#[cfg(CONFIG_USB_DEVICE_STACK_NEXT)]
pub mod usbd;
#[cfg(CONFIG_WORKQUEUE)]
pub mod workq;
#[cfg(CONFIG_ZBUS)]
pub mod zbus;
#[cfg(CONFIG_ZMS)]
pub mod zms;

pub use clocks::{counter, hwinfo, rtc, watchdog};
pub use hermes_arch::Cpu;
pub use hermes_arch_api::{Arch, ExitCode, ResetKind};
pub use hermes_kcore::buf;
pub use hermes_kcore::crc;
pub use hermes_kcore::dsp;
pub use hermes_kcore::smf;
pub use hermes_kcore::{Instant, Priority, ThreadId, device_define, sys_init};
pub use hermes_kcore::{
    base64, bitarray, cobs, getopt, hash, hash_map, hex, json, min_heap, modbus, rb, timeutil, utf8, uuid, winstream,
};
#[cfg(CONFIG_USERSPACE)]
pub use hermes_user as user;
#[cfg(CONFIG_USERSPACE)]
pub use syscall::count as syscall_count;

unsafe extern "Rust" {
    /// The application's entry point, defined with `hermes::main!`.
    safe fn hermes_app_main();
}

/// Where each port's reset path lands, on the boot stack with interrupts masked.
#[unsafe(no_mangle)]
pub extern "C" fn hermes_boot() -> ! {
    use hermes_drivers::serial::{CONSOLE, Uart};
    use hermes_kcore::device::InitLevel;
    // Before anything can use the low memory PVH left the command line in.
    #[cfg(all(CONFIG_DYNAMIC_BOOTARGS, target_arch = "x86_64"))]
    hermes_arch::capture_boot_cmdline();
    Cpu::init();
    hermes_drivers::soc::early_init();
    CONSOLE.init();
    boot::init();
    device::link();
    #[cfg(CONFIG_SRAM_REGION_PERMISSIONS)]
    {
        use hermes_drivers::memprot::{MemProtect, Protection};
        Protection::init();
    }
    #[cfg(CONFIG_MM)]
    mm::init();
    device::run_level(InitLevel::Early);
    #[cfg(CONFIG_HEAP)]
    mem::init();
    irq::init();
    #[cfg(CONFIG_CONSOLE_INPUT)]
    console::input::init();
    device::run_level(InitLevel::PreKernel1);
    start()
}

#[cfg(CONFIG_MULTITHREADING)]
fn start() -> ! {
    thread::start()
}

#[cfg(not(CONFIG_MULTITHREADING))]
fn start() -> ! {
    use hermes_kcore::device::InitLevel;
    time::init();
    device::run_level(InitLevel::PreKernel2);
    #[cfg(CONFIG_WORKQUEUE)]
    workq::init();
    #[cfg(CONFIG_LOG)]
    log::init();
    #[cfg(CONFIG_TELEMETRY)]
    telemetry::init();
    Cpu::irq_enable();
    device::run_level(InitLevel::PostKernel);
    device::run_level(InitLevel::Application);
    device::boot_finished();
    hermes_app_main();
    #[cfg(CONFIG_LOG)]
    log::flush();
    console::drain();
    Cpu::exit(ExitCode::Success)
}

// Ports refer to these from their trap path, which they can't compile out.
#[cfg(not(CONFIG_USERSPACE))]
#[unsafe(no_mangle)]
extern "C" fn hermes_syscall(_number: usize, _a0: usize, _a1: usize, _a2: usize, _a3: usize) -> usize {
    unreachable!("a system call in an image without user mode");
}

#[cfg(not(CONFIG_USERSPACE))]
#[unsafe(no_mangle)]
extern "C" fn hermes_user_fault(_cause: usize, _address: usize) {
    unreachable!("a user fault in an image without user mode");
}

// Ports refer to these from their context switch code, which the linker discards in
// an image without threads, along with these.
#[cfg(not(CONFIG_MULTITHREADING))]
#[unsafe(no_mangle)]
extern "C" fn hermes_pick_switch(_out: *mut [*mut hermes_arch_api::Context; 2]) -> bool {
    false
}

#[cfg(not(CONFIG_MULTITHREADING))]
#[unsafe(no_mangle)]
extern "C" fn hermes_thread_main(_arg: usize) -> ! {
    unreachable!("a thread started in an image without threads");
}

/// Declares the application's entry point, and takes in the modules its build rule embeds.
#[macro_export]
macro_rules! main {
    ($entry:path) => {
        include!(env!("HERMES_EMBEDDED_MODULES"));

        #[unsafe(no_mangle)]
        fn hermes_app_main() {
            $entry()
        }
    };
}

/// Ends the image, on QEMU or the simulator, once what's been logged and printed is all out: a
/// UART still sending when the machine stops would lose the end of it.
pub fn exit(code: ExitCode) -> ! {
    #[cfg(CONFIG_LOG)]
    log::flush();
    console::drain();
    Cpu::exit(code)
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    // A panic ends the image, so it never needs to be undone.
    let _ = Cpu::irq_lock();
    #[cfg(CONFIG_LOG)]
    log::on_panic();
    println!("PANIC: {}", info);
    #[cfg(CONFIG_EXCEPTION_STACK_TRACE)]
    stackwalk::print_backtrace();
    #[cfg(CONFIG_DEBUG_COREDUMP)]
    coredump::take();
    if test::in_test() {
        test::on_panic(info);
    }
    console::drain();
    let handler = FATAL_HANDLER.load(core::sync::atomic::Ordering::SeqCst);
    if !handler.is_null() {
        // SAFETY: only ever set from a `fn() -> !`, by `on_fatal_error`.
        let handler: fn() -> ! = unsafe { core::mem::transmute(handler) };
        handler();
    }
    Cpu::exit(ExitCode::Failure)
}

static FATAL_HANDLER: core::sync::atomic::AtomicPtr<()> = core::sync::atomic::AtomicPtr::new(core::ptr::null_mut());

/// What to do once a fatal error has been reported, and any core dump taken, instead of ending the
/// image: Zephyr's `k_sys_fatal_error_handler`, which applications replace, often to reboot. It runs
/// with interrupts masked, in whatever state the error left the machine, so it should do little more
/// than that.
pub fn on_fatal_error(handler: fn() -> !) {
    FATAL_HANDLER.store(handler as *mut (), core::sync::atomic::Ordering::SeqCst);
}
