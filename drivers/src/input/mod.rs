//! Input devices. What an event is is in `hermes_kcore::input`.

pub use hermes_kcore::input::{Event, EventRing, InputDevice, InputError};

/// How to find an input device, by its class alone.
pub type InputRef = &'static dyn InputDevice;

#[cfg(CONFIG_INPUT_VIRTIO)]
pub mod virtio {
    //! Keyboards, mice and tablets on virtio. It's polled, as all virtio is here, so events wait for
    //! somebody to ask, and for a while after that the device goes without places to put them.

    use super::*;
    use crate::virtio::{DmaBlock, Memory, Transport, TryLock, find};
    use hermes_kcore::virtio::input::{MEMORY, VirtioInput};
    use hermes_kcore::virtio::{DEVICE_INPUT, VirtioError};

    type Device = VirtioInput<Transport, Memory>;

    pub struct Keyboard {
        input: TryLock<Option<Device>>,
    }

    impl Keyboard {
        pub const fn new() -> Self {
            Self {
                input: TryLock::new(None),
            }
        }

        fn start(&self, block: &'static DmaBlock<MEMORY>) -> Result<(), VirtioError> {
            let input = VirtioInput::new(find(DEVICE_INPUT)?, block.memory())?;
            *self.input.try_lock().ok_or(VirtioError::Full)? = Some(input);
            Ok(())
        }

        /// What it calls itself, in bytes, up to how much room there is.
        pub fn name(&self, out: &mut [u8]) -> Result<usize, InputError> {
            let mut input = self.input.try_lock().ok_or(InputError::Busy)?;
            input
                .as_mut()
                .ok_or(InputError::Device)?
                .name(out)
                .map_err(|_| InputError::Device)
        }

        pub fn has_event(&self, kind: u16, code: u16) -> Result<bool, InputError> {
            let mut input = self.input.try_lock().ok_or(InputError::Busy)?;
            input
                .as_mut()
                .ok_or(InputError::Device)?
                .has_event(kind, code)
                .map_err(|_| InputError::Device)
        }
    }

    impl Default for Keyboard {
        fn default() -> Self {
            Self::new()
        }
    }

    impl InputDevice for Keyboard {
        fn next_event(&self) -> Result<Option<Event>, InputError> {
            let mut input = self.input.try_lock().ok_or(InputError::Busy)?;
            input
                .as_mut()
                .ok_or(InputError::Device)?
                .next_event()
                .map_err(|_| InputError::Device)
        }
    }

    macro_rules! define_virtio_input {
        ($node:ident) => {
            pub mod $node {
                use super::*;
                use hermes_kcore::device::Device as KernelDevice;

                static BLOCK: DmaBlock<MEMORY> = DmaBlock::new();
                pub static INPUT: Keyboard = Keyboard::new();
                static API: InputRef = &INPUT;

                fn init(_device: &'static KernelDevice) -> Result<(), i32> {
                    INPUT.start(&BLOCK).map_err(VirtioError::code)
                }

                hermes_kcore::device_define!(
                    pub DEVICE,
                    node = hermes_dt::nodes::$node,
                    level = PreKernel1,
                    init = init,
                    api = &API,
                );
            }
        };
    }

    hermes_dt::dt_foreach_okay_virtio_device18!(define_virtio_input);
}

#[cfg(CONFIG_INPUT_GPIO_KEYS)]
pub mod gpio_keys {
    //! Keys on GPIO pins, as Zephyr's `gpio-keys`: an interrupt on each edge makes an event, and
    //! its code is in the devicetree. There's no debouncing: nothing below the kernel has a clock.

    use super::*;
    use crate::bus::IrqCell;
    use crate::gpio::GpioRef;
    use hermes_kcore::gpio::{PinConfig, PinInterrupt};

    /// What's waiting to be picked up. A device that has more than a few keys pressed before anybody
    /// looks loses the latest.
    const QUEUE: usize = 16;

    pub struct Key {
        ring: IrqCell<EventRing<QUEUE>>,
        code: u16,
        pin: u8,
    }

    impl Key {
        pub const fn new(pin: u8, code: u16) -> Self {
            Self {
                ring: IrqCell::new(EventRing::new()),
                code,
                pin,
            }
        }

        fn edge(&self, port: GpioRef) {
            let pressed = port.get(self.pin).unwrap_or(false);
            self.ring.with(|ring| {
                ring.push(Event::key(self.code, pressed));
                ring.push(Event::sync());
            });
        }

        /// How many have been lost for want of anyone taking them.
        pub fn dropped(&self) -> u32 {
            self.ring.with(|ring| ring.dropped())
        }
    }

    impl InputDevice for Key {
        fn next_event(&self) -> Result<Option<Event>, InputError> {
            Ok(self.ring.with(|ring| ring.pop()))
        }
    }

    macro_rules! define_key {
        ($node:ident) => {
            pub mod $node {
                use super::*;
                use crate::bus::parent_api;
                use hermes_dt::nodes::$node as node;
                use hermes_kcore::device::Device;

                pub static KEY: Key = Key::new(node::PIN as u8, node::CODE as u16);
                static API: InputRef = &KEY;

                fn on_edge(_pins: u32, _arg: usize) {
                    if let Ok(port) = parent_api::<GpioRef>(node::GPIO_PATH) {
                        KEY.edge(*port);
                    }
                }

                fn init(_device: &'static Device) -> Result<(), i32> {
                    const EIO: i32 = 5;
                    let port = *parent_api::<GpioRef>(node::GPIO_PATH)?;
                    let pin = node::PIN as u8;
                    port.configure(pin, PinConfig::input()).map_err(|_| -EIO)?;
                    port.add_callback(1 << pin, on_edge, 0).map_err(|_| -EIO)?;
                    port.interrupt_configure(pin, PinInterrupt::EdgeBoth).map_err(|_| -EIO)?;
                    Ok(())
                }

                hermes_kcore::device_define!(
                    pub DEVICE,
                    node = hermes_dt::nodes::$node,
                    level = PostKernel,
                    init = init,
                    api = &API,
                );
            }
        };
    }

    hermes_dt::dt_foreach_okay_hermes_gpio_key!(define_key);
}
