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

#[cfg(any(CONFIG_INPUT_PS2_KEYBOARD, CONFIG_INPUT_PS2_MOUSE))]
mod ps2_device {
    //! What a keyboard and a mouse on PS/2 ports share: bytes from the port's callback, in its interrupt, made
    //! into events that wait in a ring for whoever asks.

    use super::*;
    use crate::bus::IrqCell;

    /// What's waiting to be picked up: a few packets, or a few keys each way.
    pub const QUEUE: usize = 64;

    pub struct Decoded<D> {
        state: IrqCell<(D, EventRing<QUEUE>)>,
    }

    impl<D> Decoded<D> {
        pub const fn new(decoder: D) -> Self {
            Self {
                state: IrqCell::new((decoder, EventRing::new())),
            }
        }

        pub fn with<T>(&self, f: impl FnOnce(&mut D, &mut EventRing<QUEUE>) -> T) -> T {
            self.state.with(|(decoder, ring)| f(decoder, ring))
        }

        /// How many events have been lost for want of anyone taking them.
        pub fn dropped(&self) -> u32 {
            self.with(|_, ring| ring.dropped())
        }
    }

    impl<D: Send> InputDevice for Decoded<D> {
        fn next_event(&self) -> Result<Option<Event>, InputError> {
            Ok(self.with(|_, ring| ring.pop()))
        }
    }
}

#[cfg(CONFIG_INPUT_PS2_KEYBOARD)]
pub mod ps2_keyboard {
    //! A keyboard on a PS/2 port: reset, put in scan code set 2 and set scanning when it starts, and its
    //! codes made into key events as they come, those between its being set scanning and its callback being set
    //! too, which the port kept. It's the child of its port's node.

    use super::ps2_device::Decoded;
    use super::*;
    use crate::bus::SetOnce;
    use hermes_kcore::ps2::keyboard::Set2;

    pub type Keyboard = Decoded<Set2>;

    macro_rules! define_ps2_keyboard {
        ($node:ident) => {
            pub mod $node {
                use super::*;
                use crate::bus::parent_api;
                use crate::ps2::{Ps2Ref, errno};
                use hermes_dt::nodes::$node as node;
                use hermes_kcore::device::Device;

                pub static KEYBOARD: Keyboard = Keyboard::new(Set2::new());
                static PORT: SetOnce<Ps2Ref> = SetOnce::new();
                static API: InputRef = &KEYBOARD;

                fn on_byte(_arg: usize, byte: u8) {
                    let damaged = PORT.get().map_or(0, |port| port.damaged());
                    KEYBOARD.with(|decoder, ring| decoder.feed(byte, damaged, &mut |event| ring.push(event)));
                }

                fn init(_device: &'static Device) -> Result<(), i32> {
                    let port = parent_api::<Ps2Ref>(node::PARENT::PATH)?;
                    PORT.set(port);
                    let port = *port;
                    hermes_kcore::ps2::keyboard::start(port).map_err(errno)?;
                    port.config(Some((on_byte, 0))).map_err(errno)
                }

                hermes_kcore::device_define!(pub DEVICE, node = node, level = PostKernel, init = init, api = &API);
            }
        };
    }

    hermes_dt::dt_foreach_okay_hermes_ps2_keyboard!(define_ps2_keyboard);
}

#[cfg(CONFIG_INPUT_PS2_MOUSE)]
pub mod ps2_mouse {
    //! A mouse on a PS/2 port: reset, asked for its wheel and set reporting when it starts, and its packets
    //! made into movements and buttons as they come. It's the child of its port's node.

    use super::ps2_device::Decoded;
    use super::*;
    use crate::bus::SetOnce;
    use hermes_kcore::ps2::mouse::Packets;

    unsafe extern "Rust" {
        /// Milliseconds since boot, from anywhere: drivers are below the kernel, whose clock it is.
        safe fn hermes_driver_uptime_ms() -> u64;
    }

    pub type Mouse = Decoded<Packets>;

    macro_rules! define_ps2_mouse {
        ($node:ident) => {
            pub mod $node {
                use super::*;
                use crate::bus::parent_api;
                use crate::ps2::{Ps2Ref, errno};
                use core::sync::atomic::{AtomicBool, Ordering};
                use hermes_dt::nodes::$node as node;
                use hermes_kcore::device::Device;

                pub static MOUSE: Mouse = Mouse::new(Packets::new(false));
                static WHEEL: AtomicBool = AtomicBool::new(false);
                static PORT: SetOnce<Ps2Ref> = SetOnce::new();
                static API: InputRef = &MOUSE;

                /// Whether it said it has a wheel when it started.
                pub fn has_wheel() -> bool {
                    WHEEL.load(Ordering::Relaxed)
                }

                fn on_byte(_arg: usize, byte: u8) {
                    let damaged = PORT.get().map_or(0, |port| port.damaged());
                    let now = hermes_driver_uptime_ms();
                    MOUSE.with(|decoder, ring| decoder.feed(byte, damaged, now, &mut |event| ring.push(event)));
                }

                fn init(_device: &'static Device) -> Result<(), i32> {
                    let port = parent_api::<Ps2Ref>(node::PARENT::PATH)?;
                    PORT.set(port);
                    let port = *port;
                    let wheel = hermes_kcore::ps2::mouse::start(port).map_err(errno)?;
                    WHEEL.store(wheel, Ordering::Relaxed);
                    MOUSE.with(|decoder, _| *decoder = Packets::new(wheel));
                    port.config(Some((on_byte, 0))).map_err(errno)
                }

                hermes_kcore::device_define!(pub DEVICE, node = node, level = PostKernel, init = init, api = &API);
            }
        };
    }

    hermes_dt::dt_foreach_okay_hermes_ps2_mouse!(define_ps2_mouse);
}
