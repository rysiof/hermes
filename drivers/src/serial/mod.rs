//! UART drivers and the chosen console.

/// A byte-oriented serial port.
pub trait Uart {
    /// Prepares the port. Safe to call once, before any other method.
    fn init(&self);
    /// Blocks until the byte is accepted by the hardware.
    fn putc(&self, byte: u8);
    /// The next byte that's arrived, if there is one, without waiting.
    fn poll_in(&self) -> Option<u8>;
    /// Whether a byte arriving raises the interrupt in the devicetree. A handler has to call
    /// [`Uart::poll_in`] until it says there's nothing left, which is also what clears it.
    fn rx_interrupt(&self, enable: bool);
    /// Waits for what [`Uart::putc`] has accepted to leave, for a port that holds on to it for long
    /// enough to be lost when the machine then stops.
    fn drain(&self) {}
}

#[cfg(CONFIG_UART_APBUART)]
pub mod apbuart;
#[cfg(CONFIG_UART_CMSDK)]
pub mod cmsdk;
#[cfg(CONFIG_UART_NRF)]
pub mod nrf_uart;
#[cfg(CONFIG_UART_NS16550)]
pub mod ns16550;
#[cfg(CONFIG_UART_NS16550_PIO)]
pub mod ns16550_pio;
#[cfg(CONFIG_UART_PL011)]
pub mod pl011;
#[cfg(CONFIG_UART_SIFIVE)]
pub mod sifive;
#[cfg(CONFIG_SIM_DEVICES)]
pub mod sim;
#[cfg(CONFIG_UART_XTENSA_SIM)]
pub mod xtensa_sim;
#[cfg(CONFIG_UART_XLNX_PS)]
pub mod xlnx_ps;

macro_rules! console_type {
    (ns16550, $node:ident) => {
        type ConsoleDevice = ns16550::Ns16550;
    };
    (hermes_ns16550_pio, $node:ident) => {
        type ConsoleDevice = ns16550_pio::Ns16550Pio;
    };
    (arm_pl011, $node:ident) => {
        type ConsoleDevice = pl011::Pl011;
    };
    (arm_cmsdk_uart, $node:ident) => {
        type ConsoleDevice = cmsdk::Cmsdk;
    };
    (xlnx_xuartps, $node:ident) => {
        type ConsoleDevice = xlnx_ps::XlnxPs;
    };
    (sifive_uart0, $node:ident) => {
        type ConsoleDevice = sifive::Sifive;
    };
    (nordic_nrf_uart, $node:ident) => {
        type ConsoleDevice = nrf_uart::NrfUart;
    };
    (gaisler_apbuart, $node:ident) => {
        type ConsoleDevice = apbuart::Apbuart;
    };
    (hermes_xtensa_sim_console, $node:ident) => {
        type ConsoleDevice = xtensa_sim::XtensaSimConsole;
    };
    (hermes_sim_console, $node:ident) => {
        type ConsoleDevice = sim::SimConsole;
    };
}
hermes_dt::dt_chosen_console!(console_type);

/// The port named by `chosen { hermes,console }`.
pub static CONSOLE: ConsoleDevice = ConsoleDevice::new(hermes_dt::chosen::console::REG_ADDR);
