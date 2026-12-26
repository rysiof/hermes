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

/// Why a byte came in wrong, or didn't: what a UART's line status says.
#[cfg(CONFIG_UART_INTERRUPT_DRIVEN)]
pub use hermes_kcore::uart::RxStop;

/// A port driven by its interrupts, as Zephyr's `uart_irq_*`: the handler fills and empties the FIFOs
/// itself. These only touch what they say, so that one direction can be on while the other's off, and
/// none of them waits.
#[cfg(CONFIG_UART_INTERRUPT_DRIVEN)]
pub trait UartIrq: Uart {
    /// Bytes the transmit FIFO holds, at most. A handler fills no more than this each time, so that
    /// a port that takes bytes as fast as they come, as QEMU's do, still lets something else run.
    const TX_FIFO: usize;

    /// What has to be set once before either interrupt, such as turning FIFOs on. Leaves both off.
    fn irq_init(&self);
    /// Whether the transmitter interrupts while it has room. Its first interrupt may need a byte
    /// written to set it off, so a caller starts with [`UartIrq::fifo_fill`].
    fn tx_irq(&self, enable: bool);
    /// Whether arriving bytes interrupt, and bytes that have sat there for a while. A CMSDK UART's
    /// interrupt only says a byte came while it was on, so look with [`UartIrq::fifo_read`] after
    /// turning it on, for any that came before.
    fn rx_irq(&self, enable: bool);
    /// As much of `data` as there's room for now, saying how much that was. It also clears what the
    /// transmitter last said, as that's been dealt with.
    fn fifo_fill(&self, data: &[u8]) -> usize;
    /// What's arrived, as far as `buf` goes, saying how many bytes, and what went wrong with the
    /// next, if anything. A byte that came with an error is dropped, and reading stops there.
    fn fifo_read(&self, buf: &mut [u8]) -> (usize, Option<RxStop>) {
        let mut count = 0;
        while count < buf.len() {
            let Some(byte) = self.poll_in() else { break };
            buf[count] = byte;
            count += 1;
        }
        (count, None)
    }
}

/// A 16550's FIFOs enabled and cleared, interrupting at 8 bytes of its 16, as Zephyr's does, or once nothing's come for
/// four characters with some waiting; or, by UART_NS16550_RX_EACH, at each byte.
#[cfg(any(CONFIG_UART_NS16550, CONFIG_UART_NS16550_PIO))]
pub(crate) const NS16550_FCR_ENABLE_AND_CLEAR: u8 = if cfg!(CONFIG_UART_NS16550_RX_EACH) {
    0b0000_0111
} else {
    0b1000_0111
};

/// What the line status register says went wrong with the byte it's about, as 16550s number them.
#[cfg(all(CONFIG_UART_INTERRUPT_DRIVEN, any(CONFIG_UART_NS16550, CONFIG_UART_NS16550_PIO)))]
pub(crate) fn ns16550_line_error(status: u8) -> Option<crate::serial::RxStop> {
    use crate::serial::RxStop;
    const OVERRUN: u8 = 1 << 1;
    const PARITY: u8 = 1 << 2;
    const FRAMING: u8 = 1 << 3;
    const BREAK: u8 = 1 << 4;
    if status & OVERRUN != 0 {
        Some(RxStop::Overrun)
    } else if status & BREAK != 0 {
        Some(RxStop::Break)
    } else if status & PARITY != 0 {
        Some(RxStop::Parity)
    } else if status & FRAMING != 0 {
        Some(RxStop::Framing)
    } else {
        None
    }
}

#[cfg(CONFIG_UART_APBUART)]
pub mod apbuart;
#[cfg(CONFIG_UART_CMSDK)]
pub mod cmsdk;
#[cfg(CONFIG_UART_MCUX_IUART)]
pub mod imx_iuart;
#[cfg(CONFIG_UART_MAX32)]
pub mod max32_uart;
#[cfg(CONFIG_UART_NRF)]
pub mod nrf_uart;
#[cfg(CONFIG_UART_NRFX_UARTE)]
pub mod nrf_uarte;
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
#[cfg(CONFIG_UART_STELLARIS)]
pub mod stellaris;
#[cfg(CONFIG_UART_STM32)]
pub mod stm32_usart;
#[cfg(CONFIG_UART_XLNX_PS)]
pub mod xlnx_ps;
#[cfg(CONFIG_UART_XTENSA_SIM)]
pub mod xtensa_sim;

macro_rules! console_type {
    (ns16550, $node:ident) => {
        pub type ConsoleDevice = ns16550::Ns16550;
    };
    (hermes_ns16550_pio, $node:ident) => {
        pub type ConsoleDevice = ns16550_pio::Ns16550Pio;
    };
    (arm_pl011, $node:ident) => {
        pub type ConsoleDevice = pl011::Pl011;
    };
    (arm_cmsdk_uart, $node:ident) => {
        pub type ConsoleDevice = cmsdk::Cmsdk;
    };
    (xlnx_xuartps, $node:ident) => {
        pub type ConsoleDevice = xlnx_ps::XlnxPs;
    };
    (sifive_uart0, $node:ident) => {
        pub type ConsoleDevice = sifive::Sifive;
    };
    (nordic_nrf_uart, $node:ident) => {
        pub type ConsoleDevice = nrf_uart::NrfUart;
    };
    (st_stm32_usart, $node:ident) => {
        pub type ConsoleDevice = stm32_usart::Stm32Usart;
    };
    (nordic_nrf_uarte, $node:ident) => {
        pub type ConsoleDevice = nrf_uarte::NrfUarte;
    };
    (adi_max32_uart, $node:ident) => {
        pub type ConsoleDevice = max32_uart::Max32Uart;
    };
    (ti_stellaris_uart, $node:ident) => {
        pub type ConsoleDevice = stellaris::Stellaris;
    };
    (nxp_imx_iuart, $node:ident) => {
        pub type ConsoleDevice = imx_iuart::ImxIuart;
    };
    (gaisler_apbuart, $node:ident) => {
        pub type ConsoleDevice = apbuart::Apbuart;
    };
    (hermes_xtensa_sim_console, $node:ident) => {
        pub type ConsoleDevice = xtensa_sim::XtensaSimConsole;
    };
    (hermes_sim_console, $node:ident) => {
        pub type ConsoleDevice = sim::SimConsole;
    };
}
hermes_dt::dt_chosen_console!(console_type);

/// The console's transmit interrupt, where it has a line of its own, as a CMSDK UART does.
#[cfg(CONFIG_UART_INTERRUPT_DRIVEN)]
macro_rules! console_tx_irq {
    (arm_cmsdk_uart, $node:ident) => {
        pub const CONSOLE_TX_IRQ: Option<(u32, u8)> = Some((
            hermes_dt::nodes::$node::IRQ_1,
            hermes_dt::nodes::$node::IRQ_PRIORITY_1,
        ));
    };
    ($compatible:ident, $node:ident) => {
        pub const CONSOLE_TX_IRQ: Option<(u32, u8)> = None;
    };
}
#[cfg(CONFIG_UART_INTERRUPT_DRIVEN)]
hermes_dt::dt_chosen_console!(console_tx_irq);

/// The port named by `chosen { hermes,console }`.
pub static CONSOLE: ConsoleDevice = ConsoleDevice::new(hermes_dt::chosen::console::REG_ADDR);
