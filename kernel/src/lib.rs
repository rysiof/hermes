//! The Hermes kernel.
#![no_std]

pub mod console;
pub mod test;

pub use hermes_arch::Cpu;
pub use hermes_arch_api::{Arch, ExitCode};

unsafe extern "Rust" {
    /// The application's entry point, defined with `hermes::main!`.
    safe fn hermes_app_main();
}

/// Where each port's reset path lands.
#[unsafe(no_mangle)]
pub extern "C" fn hermes_boot() -> ! {
    use hermes_drivers::serial::{CONSOLE, Uart};
    CONSOLE.init();
    hermes_app_main();
    Cpu::exit(ExitCode::Success)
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
    println!("PANIC: {}", info);
    if test::in_test() {
        test::on_panic(info);
    }
    Cpu::exit(ExitCode::Failure)
}
