//! The API of a loaded driver, which runs in the kernel with its full privileges.
//!
//! A module can't link against the kernel, so everything goes through a table the kernel passes
//! to its entry point. The `driver!` macro keeps that table for these functions to use.
#![no_std]

use core::sync::atomic::{AtomicPtr, Ordering};
pub use hermes_abi::{
    DriverApi, DriverIrqHandler, DriverServiceHandler, Error, LogLevel, Manifest, ModuleKind, driver_op,
};

static API: AtomicPtr<DriverApi> = AtomicPtr::new(core::ptr::null_mut());

#[doc(hidden)]
pub fn set_api(api: *const DriverApi) {
    API.store(api.cast_mut(), Ordering::Relaxed);
}

fn api() -> &'static DriverApi {
    // SAFETY: the kernel passed this to the entry point, before any of the driver ran, and it's
    // a static.
    unsafe { &*API.load(Ordering::Relaxed) }
}

/// Writes to the console.
pub fn print(text: &str) {
    (api().print)(text.as_ptr(), text.len());
}

/// Logs a message, under a name of the driver's choosing.
pub fn log(level: hermes_abi::LogLevel, module: &str, text: &str) {
    (api().log)(level as usize, module.as_ptr(), module.len(), text.as_ptr(), text.len());
}

/// The line software can raise, on this board.
pub fn soft_line() -> u32 {
    api().irq_soft_line
}

pub fn raise_soft() {
    (api().irq_raise_soft)();
}

/// A connection to a shared interrupt line, for [`irq_disconnect`].
#[derive(Clone, Copy)]
pub struct IrqConnection(i64);

/// Adds a source to a shared line. A driver must disconnect before it exits.
pub fn irq_connect_shared(
    line: u32,
    priority: u32,
    handler: DriverIrqHandler,
    arg: usize,
) -> Result<IrqConnection, Error> {
    let handle = (api().irq_connect_shared)(line, priority, handler, arg);
    if handle < 0 {
        Err(Error::NoResources)
    } else {
        Ok(IrqConnection(handle))
    }
}

pub fn irq_disconnect(connection: IrqConnection) {
    (api().irq_disconnect)(connection.0);
}

/// A service answered by a function of this driver, for [`service_unregister`].
#[derive(Clone, Copy)]
pub struct ServiceRegistration(i64);

/// Offers a function as a service. It runs in the kernel on its caller's thread. A driver must
/// unregister before it exits.
pub fn service_register(name: &str, handler: DriverServiceHandler, arg: usize) -> Result<ServiceRegistration, Error> {
    let handle = (api().service_register)(name.as_ptr(), name.len(), handler, arg);
    if handle < 0 {
        Err(Error::AlreadyExists)
    } else {
        Ok(ServiceRegistration(handle))
    }
}

pub fn service_unregister(registration: ServiceRegistration) {
    (api().service_unregister)(registration.0);
}

#[doc(hidden)]
pub fn panic_with(text: &str) -> ! {
    (api().panic)(text.as_ptr(), text.len())
}

#[doc(hidden)]
pub use hermes_user::{__host_support, __module};

/// Declares a loadable driver. `init` returns zero to say it's ready, or an error code, which
/// keeps the driver from being loaded. `exit` undoes it.
#[macro_export]
macro_rules! driver {
    (name = $name:literal, init = $init:path, exit = $exit:path) => {
        #[used]
        static MANIFEST: $crate::Manifest = $crate::Manifest::new($name, $crate::ModuleKind::Driver, 0, 0);

        #[unsafe(no_mangle)]
        extern "C" fn _start(op: usize, api: *const $crate::DriverApi) -> usize {
            $crate::set_api(api);
            // The manifest is only ever read from the image by the kernel, so this is what
            // keeps the linker from dropping it.
            let _ = unsafe { core::ptr::read_volatile(&raw const MANIFEST.magic) };
            match op {
                $crate::driver_op::INIT => $init(),
                _ => {
                    $exit();
                    0
                }
            }
        }

        #[panic_handler]
        fn panic(_info: &core::panic::PanicInfo) -> ! {
            $crate::panic_with($name)
        }

        $crate::__host_support!();
    };
}
