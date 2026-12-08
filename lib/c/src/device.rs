//! Devices for C: found by devicetree label or path, as Zephyr's `device_get_binding`, and used through
//! hermes.h's GPIO, I2C and UART calls. A `hermes_device_t *` is the kernel's `Device`, or for the name
//! "console", the console's UART, which isn't one.

use crate::errno::code;
use core::ffi::{CStr, c_char, c_int};
use hermes::device::Device;

/// What "console" finds: an address that's no `Device`, which only the UART calls take.
static CONSOLE: u8 = 0;

fn console() -> *const Device {
    (&raw const CONSOLE).cast()
}

/// # Safety
/// `name` is a C string.
#[unsafe(no_mangle)]
unsafe extern "C" fn hermes_device_get(name: *const c_char) -> *const Device {
    if name.is_null() {
        return core::ptr::null();
    }
    // SAFETY: as the caller says.
    let Ok(name) = unsafe { CStr::from_ptr(name) }.to_str() else {
        return core::ptr::null();
    };
    if name == "console" {
        return console();
    }
    hermes::device::get(name).map_or(core::ptr::null(), core::ptr::from_ref)
}

/// The kernel's device a handle is, if it's one.
fn device(handle: *const Device) -> Option<&'static Device> {
    if handle.is_null() || handle == console() {
        return None;
    }
    // SAFETY: the only handles C has are what `hermes_device_get` gave, which are static devices.
    Some(unsafe { &*handle })
}

#[unsafe(no_mangle)]
extern "C" fn hermes_device_is_ready(handle: *const Device) -> bool {
    handle == console() || device(handle).is_some_and(Device::is_ready)
}

#[unsafe(no_mangle)]
extern "C" fn hermes_uart_poll_out(handle: *const Device, c: u8) -> c_int {
    use hermes_drivers::serial::{CONSOLE as PORT, Uart};
    if handle != console() {
        return -code::ENOTSUP;
    }
    PORT.putc(c);
    0
}

/// # Safety
/// `c` is somewhere C can write a byte.
#[unsafe(no_mangle)]
unsafe extern "C" fn hermes_uart_poll_in(handle: *const Device, c: *mut u8) -> c_int {
    use hermes_drivers::serial::{CONSOLE as PORT, Uart};
    if handle != console() || c.is_null() {
        return -code::ENOTSUP;
    }
    match PORT.poll_in() {
        Some(byte) => {
            // SAFETY: as the caller says.
            unsafe { c.write(byte) };
            0
        }
        None => -1,
    }
}

#[cfg(CONFIG_GPIO)]
mod gpio {
    use super::*;
    use alloc::boxed::Box;
    use hermes::gpio::{GpioError, PinConfig, PinInterrupt, PinMode, Pull};
    use hermes_drivers::gpio::GpioRef;

    const INPUT: u32 = 1 << 16;
    const OUTPUT: u32 = 1 << 17;
    const OUTPUT_INIT_LOW: u32 = 1 << 18;
    const OUTPUT_INIT_HIGH: u32 = 1 << 19;
    const PULL_UP: u32 = 1 << 4;
    const PULL_DOWN: u32 = 1 << 5;
    const ACTIVE_LOW: u32 = 1 << 0;

    fn port(handle: *const Device) -> Result<GpioRef, c_int> {
        let device = device(handle).ok_or(-code::EINVAL)?;
        if !device.is_ready() {
            return Err(-code::ENODEV);
        }
        device.api::<GpioRef>().copied().ok_or(-code::ENOTSUP)
    }

    fn error(error: GpioError) -> c_int {
        match error {
            GpioError::InvalidPin => -code::EINVAL,
            GpioError::NotOutput => -code::EPERM,
            GpioError::NoCallbackSlot => -code::ENOMEM,
            GpioError::Busy => -code::EBUSY,
            GpioError::Io => -code::EIO,
            GpioError::Unsupported | GpioError::NoSuchCallback => -code::ENOTSUP,
        }
    }

    fn pin(pin: u32) -> Result<u8, c_int> {
        u8::try_from(pin).map_err(|_| -code::EINVAL)
    }

    #[unsafe(no_mangle)]
    extern "C" fn hermes_gpio_configure(handle: *const Device, number: u32, flags: u32) -> c_int {
        let run = || -> Result<(), c_int> {
            let port = port(handle)?;
            let number = pin(number)?;
            // An output that's to keep its level starts at what it reads as now.
            let mode = match (flags & INPUT != 0, flags & OUTPUT != 0) {
                (_, true) if flags & OUTPUT_INIT_HIGH != 0 => PinMode::Output { initial: true },
                (_, true) if flags & OUTPUT_INIT_LOW != 0 => PinMode::Output { initial: false },
                (_, true) => PinMode::Output {
                    initial: port.get(number).unwrap_or(false),
                },
                (true, false) => PinMode::Input,
                // Zephyr's "disconnected", which the kernel's ports have no state for.
                (false, false) => return Err(-code::ENOTSUP),
            };
            let pull = match (flags & PULL_UP != 0, flags & PULL_DOWN != 0) {
                (true, false) => Pull::Up,
                (false, true) => Pull::Down,
                (false, false) => Pull::None,
                (true, true) => return Err(-code::EINVAL),
            };
            let config = PinConfig {
                mode,
                pull,
                active_low: flags & ACTIVE_LOW != 0,
            };
            port.configure(number, config).map_err(error)
        };
        run().err().unwrap_or(0)
    }

    #[unsafe(no_mangle)]
    extern "C" fn hermes_gpio_set(handle: *const Device, number: u32, value: c_int) -> c_int {
        let run = || port(handle)?.set(pin(number)?, value != 0).map_err(error);
        run().err().unwrap_or(0)
    }

    #[unsafe(no_mangle)]
    extern "C" fn hermes_gpio_get(handle: *const Device, number: u32) -> c_int {
        let run = || port(handle)?.get(pin(number)?).map_err(error);
        match run() {
            Ok(value) => c_int::from(value),
            Err(error) => error,
        }
    }

    #[unsafe(no_mangle)]
    extern "C" fn hermes_gpio_toggle(handle: *const Device, number: u32) -> c_int {
        let run = || port(handle)?.toggle(pin(number)?).map_err(error);
        run().err().unwrap_or(0)
    }

    #[unsafe(no_mangle)]
    extern "C" fn hermes_gpio_interrupt_configure(handle: *const Device, number: u32, mode: c_int) -> c_int {
        let run = || {
            // Zephyr's GPIO_INT_EDGE_RISING and the rest are to the active level, as the kernel's are.
            let mode = match mode {
                0 => PinInterrupt::Disabled,
                1 => PinInterrupt::EdgeToActive,
                2 => PinInterrupt::EdgeToInactive,
                3 => PinInterrupt::EdgeBoth,
                4 => PinInterrupt::LevelActive,
                5 => PinInterrupt::LevelInactive,
                _ => return Err(-code::EINVAL),
            };
            port(handle)?.interrupt_configure(pin(number)?, mode).map_err(error)
        };
        run().err().unwrap_or(0)
    }

    /// What a C callback was registered with, which the kernel's handler is given the address of.
    struct Callback {
        function: unsafe extern "C" fn(*const Device, u32, *mut core::ffi::c_void),
        port: *const Device,
        arg: *mut core::ffi::c_void,
    }

    fn trampoline(pins: u32, arg: usize) {
        // SAFETY: `arg` is a `Callback` `hermes_gpio_add_callback` leaked, which is never freed.
        let callback = unsafe { &*(arg as *const Callback) };
        // SAFETY: C's function, with what it was registered with, as its type says.
        unsafe { (callback.function)(callback.port, pins, callback.arg) };
    }

    #[unsafe(no_mangle)]
    extern "C" fn hermes_gpio_add_callback(
        handle: *const Device,
        pins: u32,
        function: Option<unsafe extern "C" fn(*const Device, u32, *mut core::ffi::c_void)>,
        arg: *mut core::ffi::c_void,
    ) -> c_int {
        let run = || {
            let port = port(handle)?;
            let function = function.ok_or(-code::EINVAL)?;
            // Registrations last for good, as there's no call to take one away.
            let callback = Box::leak(Box::new(Callback {
                function,
                port: handle,
                arg,
            }));
            port.add_callback(pins, trampoline, core::ptr::from_ref(callback) as usize)
                .map(|_| ())
                .map_err(error)
        };
        run().err().unwrap_or(0)
    }
}

#[cfg(CONFIG_I2C)]
mod i2c {
    use super::*;
    use hermes::i2c::I2cError;
    use hermes_drivers::i2c::I2cRef;

    fn bus(handle: *const Device) -> Result<I2cRef, c_int> {
        let device = device(handle).ok_or(-code::EINVAL)?;
        if !device.is_ready() {
            return Err(-code::ENODEV);
        }
        device.api::<I2cRef>().copied().ok_or(-code::ENOTSUP)
    }

    fn error(error: I2cError) -> c_int {
        match error {
            I2cError::AddressNack => -code::ENXIO,
            I2cError::InvalidMessage => -code::EINVAL,
            _ => -code::EIO,
        }
    }

    fn address(address: u16) -> Result<u8, c_int> {
        u8::try_from(address).ok().filter(|a| *a < 0x80).ok_or(-code::EINVAL)
    }

    /// # Safety
    /// `data` is `length` bytes C can read, or null with none.
    unsafe fn slice<'a>(data: *const u8, length: usize) -> &'a [u8] {
        if length == 0 {
            &[]
        } else {
            // SAFETY: as the caller says.
            unsafe { core::slice::from_raw_parts(data, length) }
        }
    }

    /// # Safety
    /// As for `slice`, for C to write.
    unsafe fn slice_mut<'a>(data: *mut u8, length: usize) -> &'a mut [u8] {
        if length == 0 {
            &mut []
        } else {
            // SAFETY: as the caller says.
            unsafe { core::slice::from_raw_parts_mut(data, length) }
        }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn hermes_i2c_write(handle: *const Device, to: u16, data: *const u8, length: usize) -> c_int {
        // SAFETY: as hermes.h says the caller gives it.
        let data = unsafe { slice(data, length) };
        let run = || bus(handle)?.write(address(to)?, data).map_err(error);
        run().err().unwrap_or(0)
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn hermes_i2c_read(handle: *const Device, from: u16, buffer: *mut u8, length: usize) -> c_int {
        // SAFETY: as above.
        let buffer = unsafe { slice_mut(buffer, length) };
        let mut run = || bus(handle)?.read(address(from)?, buffer).map_err(error);
        run().err().unwrap_or(0)
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn hermes_i2c_write_read(
        handle: *const Device,
        to: u16,
        out: *const u8,
        out_length: usize,
        input: *mut u8,
        in_length: usize,
    ) -> c_int {
        // SAFETY: as above.
        let (out, input) = unsafe { (slice(out, out_length), slice_mut(input, in_length)) };
        let mut run = || bus(handle)?.write_read(address(to)?, out, input).map_err(error);
        run().err().unwrap_or(0)
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn hermes_i2c_reg_read_byte(
        handle: *const Device,
        to: u16,
        register: u8,
        value: *mut u8,
    ) -> c_int {
        if value.is_null() {
            return -code::EINVAL;
        }
        let mut byte = [0];
        let mut run = || {
            bus(handle)?
                .write_read(address(to)?, &[register], &mut byte)
                .map_err(error)
        };
        match run() {
            Ok(()) => {
                // SAFETY: as hermes.h says the caller gives it.
                unsafe { value.write(byte[0]) };
                0
            }
            Err(error) => error,
        }
    }

    #[unsafe(no_mangle)]
    extern "C" fn hermes_i2c_reg_write_byte(handle: *const Device, to: u16, register: u8, value: u8) -> c_int {
        let run = || bus(handle)?.write(address(to)?, &[register, value]).map_err(error);
        run().err().unwrap_or(0)
    }
}
