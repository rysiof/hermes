use super::*;
use std::collections::VecDeque;
use std::vec::Vec;

/// The UART as the LM3S6965's datasheet describes it, from its registers: a receive FIFO of 16 words with FEN on
/// and of one with it off, errors carried in each word and gathered in RSR, raw interrupts that ICR clears and a
/// line that's RIS masked by IM.
#[derive(Default)]
struct Uart {
    ctl: u32,
    lcrh: u32,
    ibrd: u32,
    fbrd: u32,
    /// The divisors as they were when LCRH was last written, which is what takes them.
    latched: (u32, u32),
    im: u32,
    ris: u32,
    rsr: u32,
    rx: VecDeque<u32>,
    sent: Vec<u8>,
    /// Room in the transmit FIFO, which nothing empties unless a test does.
    tx_room: usize,
    lost: usize,
}

impl Uart {
    fn new() -> Self {
        Self {
            ctl: CTL_TXE | CTL_RXE,
            tx_room: FIFO,
            ..Self::default()
        }
    }

    fn depth(&self) -> usize {
        if self.lcrh & LCRH_FEN != 0 { FIFO } else { 1 }
    }

    /// A byte coming down the line, with an error of its own as DR's bits.
    fn arrive(&mut self, byte: u8, error: u32) {
        if self.ctl & (CTL_UARTEN | CTL_RXE) != CTL_UARTEN | CTL_RXE {
            self.lost += 1;
            return;
        }
        if self.rx.len() == self.depth() {
            // The FIFO's bytes stay; this one's lost, and the last in the FIFO says so.
            self.lost += 1;
            self.rsr |= DR_OE >> 8;
            self.ris |= INT_OE;
            if let Some(last) = self.rx.back_mut() {
                *last |= DR_OE;
            }
            return;
        }
        self.rx.push_back(u32::from(byte) | error);
        self.rsr |= error >> 8;
        if error & DR_FE != 0 {
            self.ris |= INT_FE;
        }
        if error & DR_PE != 0 {
            self.ris |= INT_PE;
        }
        if error & DR_BE != 0 {
            self.ris |= INT_BE;
        }
        self.ris |= INT_RX;
    }

    fn line(&self) -> bool {
        self.ris & self.im != 0
    }
}

struct UartRegs<'a>(&'a mut Uart);

impl Regs for UartRegs<'_> {
    fn read(&mut self, offset: usize) -> u32 {
        let uart = &mut *self.0;
        match offset {
            DR => {
                let word = uart.rx.pop_front().unwrap_or(0);
                if uart.rx.is_empty() {
                    uart.ris &= !(INT_RX | INT_RT);
                }
                word
            }
            RSR_ECR => uart.rsr,
            FR => {
                let mut flags = 0;
                if uart.rx.is_empty() {
                    flags |= FR_RXFE;
                }
                if uart.rx.len() == uart.depth() {
                    flags |= FR_RXFF;
                }
                if uart.tx_room == 0 {
                    flags |= FR_TXFF;
                }
                flags
            }
            IBRD => uart.ibrd,
            FBRD => uart.fbrd,
            LCRH => uart.lcrh,
            CTL => uart.ctl,
            IM => uart.im,
            RIS => uart.ris,
            MIS => uart.ris & uart.im,
            _ => 0,
        }
    }

    fn write(&mut self, offset: usize, value: u32) {
        let uart = &mut *self.0;
        match offset {
            DR => {
                assert_ne!(uart.ctl & CTL_UARTEN, 0, "sent with the UART off");
                assert!(uart.tx_room > 0, "the transmit FIFO overrun");
                uart.tx_room -= 1;
                uart.sent.push(value as u8);
            }
            RSR_ECR => uart.rsr = 0,
            IBRD => uart.ibrd = value,
            FBRD => uart.fbrd = value,
            LCRH => {
                if value & LCRH_FEN == 0 {
                    uart.rx.clear();
                }
                uart.lcrh = value;
                uart.latched = (uart.ibrd, uart.fbrd);
            }
            CTL => uart.ctl = value,
            IM => uart.im = value,
            ICR => uart.ris &= !value,
            _ => {}
        }
    }
}

fn started() -> Uart {
    let mut uart = Uart::new();
    uart.rx.push_back(u32::from(b'?'));
    start(&mut UartRegs(&mut uart), 12_500_000, 115_200);
    uart
}

#[test]
fn divisors_are_the_datasheets_rounded_to_the_nearest_64th() {
    // The datasheet's own example: 20 MHz at 115200 is 10.8507, IBRD 10 and FBRD 54.
    assert_eq!(divisors(20_000_000, 115_200), (10, 54));
    // 12.5 MHz: 6.7817, 6 and 50.
    assert_eq!(divisors(12_500_000, 115_200), (6, 50));
    // 12 MHz, Zephyr's: 6.5104, 6 and 33.
    assert_eq!(divisors(12_000_000, 115_200), (6, 33));
    // A fraction that rounds up to a whole one carries into IBRD.
    assert_eq!(divisors(16 * 9600 * 5 + 16 * 9600 - 1, 9600), (6, 0));
    assert_eq!(divisors(16 * 9600 * 4, 9600), (4, 0));
}

#[test]
fn starting_takes_the_divisors_turns_both_fifos_on_and_empties_what_was_left() {
    let uart = started();
    assert_eq!(uart.latched, (6, 50));
    assert_eq!(uart.lcrh, LCRH_WLEN_8 | LCRH_FEN);
    assert_eq!(uart.ctl, CTL_UARTEN | CTL_TXE | CTL_RXE);
    assert_eq!(uart.im, 0);
    assert!(uart.rx.is_empty());
}

#[test]
fn a_burst_of_sixteen_waits_in_the_fifo_and_comes_out_whole() {
    let mut uart = started();
    for byte in 0..16 {
        uart.arrive(b'a' + byte, 0);
    }
    assert_eq!(uart.lost, 0);
    let mut buf = [0; 32];
    assert_eq!(read_fifo(&mut UartRegs(&mut uart), &mut buf), (16, None));
    assert_eq!(&buf[..16], b"abcdefghijklmnop");
    assert_eq!(uart.ris & INT_RX, 0);
}

#[test]
fn an_overrun_keeps_the_fifos_bytes_says_so_after_them_and_is_cleared() {
    let mut uart = started();
    mask(&mut UartRegs(&mut uart), INT_RECEIVE, true);
    for byte in 0..18 {
        uart.arrive(byte, 0);
    }
    assert_eq!(uart.lost, 2);
    assert!(uart.line());
    let mut buf = [0; 32];
    let (count, stop) = read_fifo(&mut UartRegs(&mut uart), &mut buf);
    // All sixteen that fitted, the last of them the one that says the next was lost.
    assert_eq!((count, stop), (16, Some(RxStop::Overrun)));
    assert_eq!(&buf[..16], &(0..16).collect::<Vec<u8>>()[..]);
    assert_eq!(uart.rsr, 0, "RSR's overrun not cleared by ECR");
    assert_eq!(uart.ris & INT_OE, 0, "the overrun interrupt left raised");
    assert!(!uart.line());
    // And then it's as it was.
    uart.arrive(b'z', 0);
    assert_eq!(read_fifo(&mut UartRegs(&mut uart), &mut buf), (1, None));
    assert_eq!(buf[0], b'z');
}

#[test]
fn a_byte_with_a_framing_parity_or_break_error_is_dropped_and_reading_stops_there() {
    for (error, why) in [
        (DR_FE, RxStop::Framing),
        (DR_PE, RxStop::Parity),
        (DR_BE | DR_FE, RxStop::Break),
    ] {
        let mut uart = started();
        uart.arrive(b'a', 0);
        uart.arrive(b'b', error);
        uart.arrive(b'c', 0);
        let mut buf = [0; 8];
        assert_eq!(read_fifo(&mut UartRegs(&mut uart), &mut buf), (1, Some(why)));
        assert_eq!(buf[0], b'a');
        assert_eq!(uart.rsr, 0);
        assert_eq!(uart.ris & INT_ERRORS, 0);
        assert_eq!(read_fifo(&mut UartRegs(&mut uart), &mut buf), (1, None));
        assert_eq!(buf[0], b'c');
    }
}

#[test]
fn polling_passes_over_errors_and_keeps_the_byte_with_the_overrun() {
    let mut uart = started();
    uart.arrive(b'x', DR_PE);
    uart.arrive(b'y', 0);
    assert_eq!(poll_in(&mut UartRegs(&mut uart)), Some(b'y'));
    assert_eq!(poll_in(&mut UartRegs(&mut uart)), None);
    for byte in 0..17 {
        uart.arrive(byte, 0);
    }
    let polled: Vec<u8> = core::iter::from_fn(|| poll_in(&mut UartRegs(&mut uart))).collect();
    assert_eq!(polled, (0..16).collect::<Vec<u8>>());
    assert_eq!(uart.rsr, 0);
}

#[test]
fn filling_stops_at_a_full_fifo_and_at_sixteen() {
    let mut uart = started();
    uart.tx_room = 3;
    assert_eq!(fifo_fill(&mut UartRegs(&mut uart), b"hello"), 3);
    assert_eq!(uart.sent, b"hel");
    uart.tx_room = 64;
    assert_eq!(fifo_fill(&mut UartRegs(&mut uart), &[b'.'; 40]), FIFO);
}
