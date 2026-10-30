//! The Hermes kernel.
#![no_std]

pub mod console;
pub mod irq;
pub mod lock;
#[cfg(CONFIG_HEAP)]
pub mod mem;
pub mod sync;
pub mod test;
#[cfg(CONFIG_MULTITHREADING)]
pub mod thread;
pub mod time;
#[cfg(CONFIG_WORKQUEUE)]
pub mod workq;

pub use hermes_arch::Cpu;
pub use hermes_arch_api::{Arch, ExitCode};
pub use hermes_kcore::{Instant, Priority, ThreadId};

unsafe extern "Rust" {
    /// The application's entry point, defined with `hermes::main!`.
    safe fn hermes_app_main();
}

/// Where each port's reset path lands, on the boot stack with interrupts masked.
#[unsafe(no_mangle)]
pub extern "C" fn hermes_boot() -> ! {
    use hermes_drivers::serial::{CONSOLE, Uart};
    Cpu::init();
    CONSOLE.init();
    #[cfg(CONFIG_HEAP)]
    mem::init();
    irq::init();
    start()
}

#[cfg(CONFIG_MULTITHREADING)]
fn start() -> ! {
    thread::start()
}

#[cfg(not(CONFIG_MULTITHREADING))]
fn start() -> ! {
    time::init();
    #[cfg(CONFIG_WORKQUEUE)]
    workq::init();
    Cpu::irq_enable();
    hermes_app_main();
    Cpu::exit(ExitCode::Success)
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

/// Declares the application's entry point.
#[macro_export]
macro_rules! main {
    ($entry:path) => {
        #[unsafe(no_mangle)]
        fn hermes_app_main() {
            $entry()
        }
    };
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    // A panic ends the image, so it never needs to be undone.
    let _ = Cpu::irq_lock();
    println!("PANIC: {}", info);
    if test::in_test() {
        test::on_panic(info);
    }
    Cpu::exit(ExitCode::Failure)
}
