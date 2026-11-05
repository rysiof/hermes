//! The nRF52840's RADIO in its IEEE 802.15.4 mode, 250 kbit/s O-QPSK: Zephyr's `ieee802154_nrf5`, which is
//! Nordic's nRF 802.15.4 radio driver underneath. This is a driver of its own, written from the product
//! specification's chapter on the RADIO, for 802.15.4 alone: Bluetooth LE's mode of the same RADIO is
//! another driver's. See docs/DESIGN.md §7.50.
//!
//! **Frames by EasyDMA.** PACKETPTR points at a buffer in RAM of the PHR, the length, then the PSDU. The
//! RADIO's tasks move it between disabled, receiving and sending; SHORTS chain them so that a frame received
//! or sent disables it again, and DISABLED is the interrupt that moves this driver on.
//!
//! **Acknowledgements are sent from the interrupt.** A frame for this device that asks for one is answered as
//! soon as it's in, before anything else is let near the radio, as Nordic's driver does with TIFS; and a
//! transmission that wants one listens again at once, for the thread waiting in the MAC to see.
//!
//! **The FCS is checked here, by software.** The RADIO checks it too and says so in CRCSTATUS, but an
//! emulator may not, and a frame whose FCS is wrong is never taken or acknowledged either way.
//!
//! **CCA is carrier sense from the receiver.** A frame's start, FRAMESTART or ADDRESS, until its END, is a busy
//! channel, as CCA mode 2 has it. The RADIO's own CCA engine and energy detection (CCASTART, EDSTART) aren't
//! used: Renode 1.17.0's RADIO has neither.

use super::{Identity, Radio, RadioError, RadioStats, TxState};
use crate::shared::IrqCell;
use core::cell::UnsafeCell;
use core::sync::atomic::{Ordering, compiler_fence};
use hermes_kcore::ieee802154::frame::{self, MAX_PSDU};
use hermes_kcore::ieee802154::mac::{self, Duplicates};

const TASKS_TXEN: usize = 0x000;
const TASKS_RXEN: usize = 0x004;
const TASKS_DISABLE: usize = 0x010;
const EVENTS_READY: usize = 0x100;
const EVENTS_ADDRESS: usize = 0x104;
const EVENTS_END: usize = 0x10c;
const EVENTS_DISABLED: usize = 0x110;
const EVENTS_FRAMESTART: usize = 0x138;
const EVENTS_TXREADY: usize = 0x154;
const EVENTS_RXREADY: usize = 0x158;
const SHORTS: usize = 0x200;
const INTENSET: usize = 0x304;
const INTENCLR: usize = 0x308;
const CRCSTATUS: usize = 0x400;
const PACKETPTR: usize = 0x504;
const FREQUENCY: usize = 0x508;
const TXPOWER: usize = 0x50c;
const MODE: usize = 0x510;
const PCNF0: usize = 0x514;
const PCNF1: usize = 0x518;
const CRCCNF: usize = 0x534;
const CRCPOLY: usize = 0x538;
const CRCINIT: usize = 0x53c;
const SFD: usize = 0x660;
const POWER: usize = 0xffc;

/// MODE's Ieee802154_250Kbit.
const MODE_IEEE802154: u32 = 15;
/// PCNF0: an 8-bit length field, a preamble of 32 zero bits, and the CRC counted in the length.
const PCNF0_IEEE802154: u32 = 8 | 2 << 24 | 1 << 26;
/// CRCCNF: two bytes, starting after the PHR as 802.15.4 has it (SKIPADDR = Ieee802154).
const CRCCNF_IEEE802154: u32 = 2 | 2 << 8;
const CRC_POLYNOMIAL: u32 = 0x1_1021;
const SFD_IEEE802154: u32 = 0xa7;

const SHORT_END_DISABLE: u32 = 1 << 1;
const SHORT_TXREADY_START: u32 = 1 << 18;
const SHORT_RXREADY_START: u32 = 1 << 19;

const INT_ADDRESS: u32 = 1 << 1;
const INT_END: u32 = 1 << 3;
const INT_DISABLED: u32 = 1 << 4;
const INT_FRAMESTART: u32 = 1 << 14;
const INTERRUPTS: u32 = INT_ADDRESS | INT_END | INT_DISABLED | INT_FRAMESTART;

/// The FICR's DEVICEID, 64 bits that differ from chip to chip.
const FICR_DEVICEID: usize = 0x1000_0060;
/// Nordic's OUI, which Zephyr puts in front of DEVICEID to make an EUI-64.
const NORDIC_OUI: u64 = 0xf4_ce_36;

/// How many frames can wait for the MAC's thread.
const RX_QUEUE: usize = 4;
const BUFFER: usize = 1 + MAX_PSDU;

/// A buffer EasyDMA reads or writes: only touched by the CPU with the radio's interrupt masked, and when
/// the radio isn't using it.
struct Dma(UnsafeCell<[u8; BUFFER]>);

// SAFETY: it's only reached through `Nrf5::buffer`, inside `IrqCell::with`, so with interrupts masked; and
// the RADIO's own use of it is ordered by the tasks and events around that.
unsafe impl Sync for Dma {}

impl Dma {
    const fn new() -> Self {
        Dma(UnsafeCell::new([0; BUFFER]))
    }

    fn address(&self) -> u32 {
        self.0.get() as u32
    }
}

static RX_BUFFER: Dma = Dma::new();
static TX_BUFFER: Dma = Dma::new();
static ACK_BUFFER: Dma = Dma::new();

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Phase {
    Off,
    /// Receiving into RX_BUFFER.
    Rx,
    /// Told to disable so that TX_BUFFER can go.
    RxToTx,
    /// Sending TX_BUFFER.
    Tx,
    /// Sending an acknowledgement from ACK_BUFFER.
    Ack,
}

struct State {
    phase: Phase,
    identity: Identity,
    notify: Option<fn()>,
    /// A frame's started coming in and hasn't ended.
    receiving: bool,
    tx: TxState,
    /// The sequence number of an acknowledgement being listened for.
    awaiting: Option<u8>,
    queue: [[u8; BUFFER]; RX_QUEUE],
    head: usize,
    count: usize,
    duplicates: Duplicates<8>,
    stats: RadioStats,
}

pub struct Nrf5 {
    base: usize,
    state: IrqCell<State>,
}

/// FREQUENCY's value for a channel of the 2.4 GHz band, 2405 MHz and every 5 MHz on, above 2400 MHz.
pub const fn frequency(channel: u8) -> Option<u32> {
    if !matches!(channel, 11..=26) {
        return None;
    }
    Some(5 + 5 * (channel as u32 - 11))
}

impl Nrf5 {
    pub const fn new(base: usize) -> Self {
        Nrf5 {
            base,
            state: IrqCell::new(State {
                phase: Phase::Off,
                identity: Identity {
                    pan: frame::BROADCAST,
                    short: frame::NO_SHORT,
                    extended: 0,
                    coordinator: false,
                },
                notify: None,
                receiving: false,
                tx: TxState::Idle,
                awaiting: None,
                queue: [[0; BUFFER]; RX_QUEUE],
                head: 0,
                count: 0,
                duplicates: Duplicates::new(),
                stats: RadioStats {
                    rx_frames: 0,
                    rx_bad_fcs: 0,
                    rx_not_for_us: 0,
                    rx_dropped_full: 0,
                    acks_sent: 0,
                    tx_frames: 0,
                    acks_received: 0,
                },
            }),
        }
    }

    fn read(&self, offset: usize) -> u32 {
        // SAFETY: this device's register block, from the devicetree.
        unsafe { ((self.base + offset) as *const u32).read_volatile() }
    }

    fn write(&self, offset: usize, value: u32) {
        // SAFETY: as above.
        unsafe { ((self.base + offset) as *mut u32).write_volatile(value) };
    }

    /// What's in one of the buffers. Only with the state's cell held, which masks the radio's interrupt.
    #[allow(clippy::mut_from_ref)]
    fn buffer(_state: &mut State, dma: &'static Dma) -> &'static mut [u8; BUFFER] {
        compiler_fence(Ordering::SeqCst);
        // SAFETY: the caller holds the state's cell, so nothing else on this CPU is in here, and the
        // radio's done with the buffer, by the phase it's in.
        unsafe { &mut *dma.0.get() }
    }

    fn listen(&self) {
        self.write(PACKETPTR, RX_BUFFER.address());
        self.write(SHORTS, SHORT_RXREADY_START | SHORT_END_DISABLE);
        self.write(TASKS_RXEN, 1);
    }

    fn send_from(&self, dma: &'static Dma) {
        compiler_fence(Ordering::SeqCst);
        self.write(PACKETPTR, dma.address());
        self.write(SHORTS, SHORT_TXREADY_START | SHORT_END_DISABLE);
        self.write(TASKS_TXEN, 1);
    }

    /// A frame's been received into RX_BUFFER: queue it if it's for this device, and say whether to
    /// acknowledge it, and with what sequence number.
    fn received(&self, s: &mut State) -> Option<u8> {
        let crc_ok = self.read(CRCSTATUS) & 1 != 0;
        let rx = Self::buffer(s, &RX_BUFFER);
        let length = usize::from(rx[0]).min(MAX_PSDU);
        let psdu = &rx[1..1 + length];
        if let Some(seq) = frame::acked_seq(psdu) {
            if s.awaiting == Some(seq) && s.tx == TxState::AwaitingAck {
                s.awaiting = None;
                s.tx = TxState::Done { acked: true };
                s.stats.acks_received += 1;
            }
            return None;
        }
        if !crc_ok || !frame::fcs_ok(psdu) {
            s.stats.rx_bad_fcs += 1;
            return None;
        }
        let verdict = mac::receive(&s.identity, &mut s.duplicates, psdu);
        match verdict.take {
            Ok(()) => {
                if s.count < RX_QUEUE {
                    let slot = (s.head + s.count) % RX_QUEUE;
                    s.queue[slot][..1 + length].copy_from_slice(&rx[..1 + length]);
                    s.count += 1;
                    s.stats.rx_frames += 1;
                } else {
                    // No room, so no acknowledgement either: the sender tries again.
                    s.stats.rx_dropped_full += 1;
                    return None;
                }
            }
            Err(mac::Dropped::Duplicate) => {}
            Err(_) => s.stats.rx_not_for_us += 1,
        }
        verdict.ack.then_some(psdu[2])
    }

    /// The radio's interrupt.
    pub fn on_interrupt(&self) {
        let notify = self.state.with(|s| {
            let mut notify = false;
            for event in [EVENTS_READY, EVENTS_TXREADY, EVENTS_RXREADY] {
                if self.read(event) != 0 {
                    self.write(event, 0);
                }
            }
            if self.read(EVENTS_FRAMESTART) != 0 || self.read(EVENTS_ADDRESS) != 0 {
                self.write(EVENTS_FRAMESTART, 0);
                self.write(EVENTS_ADDRESS, 0);
                if s.phase == Phase::Rx {
                    s.receiving = true;
                }
            }
            if self.read(EVENTS_END) != 0 {
                self.write(EVENTS_END, 0);
                s.receiving = false;
            }
            if self.read(EVENTS_DISABLED) == 0 {
                return false;
            }
            self.write(EVENTS_DISABLED, 0);
            s.receiving = false;
            match s.phase {
                Phase::Off => {}
                Phase::Rx => {
                    let before = s.count;
                    let acknowledge = self.received(s);
                    notify |= s.count != before || matches!(s.tx, TxState::Done { .. });
                    if let Some(seq) = acknowledge {
                        let ack = frame::ack(seq, false);
                        let buffer = Self::buffer(s, &ACK_BUFFER);
                        buffer[0] = ack.len() as u8;
                        buffer[1..1 + ack.len()].copy_from_slice(&ack);
                        s.phase = Phase::Ack;
                        s.stats.acks_sent += 1;
                        self.send_from(&ACK_BUFFER);
                    } else {
                        self.listen();
                    }
                }
                Phase::RxToTx => {
                    s.phase = Phase::Tx;
                    self.send_from(&TX_BUFFER);
                }
                Phase::Tx => {
                    s.stats.tx_frames += 1;
                    s.phase = Phase::Rx;
                    s.tx = if s.awaiting.is_some() {
                        TxState::AwaitingAck
                    } else {
                        TxState::Done { acked: false }
                    };
                    notify = true;
                    self.listen();
                }
                Phase::Ack => {
                    s.phase = Phase::Rx;
                    self.listen();
                }
            }
            notify
        });
        if notify && let Some(callback) = self.state.with(|s| s.notify) {
            callback();
        }
    }
}

impl Radio for Nrf5 {
    fn extended_address(&self) -> u64 {
        // SAFETY: the FICR is read-only memory every nRF52 has at this address.
        let id = unsafe {
            let low = (FICR_DEVICEID as *const u32).read_volatile();
            let high = ((FICR_DEVICEID + 4) as *const u32).read_volatile();
            u64::from(high) << 32 | u64::from(low)
        };
        NORDIC_OUI << 40 | (id & 0xff_ffff_ffff)
    }

    fn start(&self, channel: u8, identity: Identity, notify: fn()) -> Result<(), RadioError> {
        let frequency = frequency(channel).ok_or(RadioError::Invalid)?;
        self.state.with(|s| {
            s.identity = identity;
            s.notify = Some(notify);
            self.write(INTENCLR, u32::MAX);
            self.write(POWER, 1);
            self.write(MODE, MODE_IEEE802154);
            self.write(PCNF0, PCNF0_IEEE802154);
            self.write(PCNF1, MAX_PSDU as u32);
            self.write(CRCCNF, CRCCNF_IEEE802154);
            self.write(CRCPOLY, CRC_POLYNOMIAL);
            self.write(CRCINIT, 0);
            self.write(SFD, SFD_IEEE802154);
            self.write(TXPOWER, 0);
            self.write(FREQUENCY, frequency);
            for event in [
                EVENTS_READY,
                EVENTS_ADDRESS,
                EVENTS_END,
                EVENTS_DISABLED,
                EVENTS_FRAMESTART,
            ] {
                self.write(event, 0);
            }
            self.write(INTENSET, INTERRUPTS);
            s.phase = Phase::Rx;
            self.listen();
        });
        Ok(())
    }

    fn set_identity(&self, identity: Identity) {
        self.state.with(|s| s.identity = identity);
    }

    fn channel_clear(&self) -> bool {
        self.state.with(|s| s.phase == Phase::Rx && !s.receiving)
    }

    fn transmit(&self, psdu: &[u8], ack: Option<u8>) -> Result<(), RadioError> {
        if psdu.len() > MAX_PSDU || psdu.len() < frame::FCS_LEN + 3 {
            return Err(RadioError::Invalid);
        }
        self.state.with(|s| {
            match s.phase {
                Phase::Off => return Err(RadioError::Off),
                Phase::Rx if !s.receiving && s.tx == TxState::Idle => {}
                _ => return Err(RadioError::Busy),
            }
            let tx = Self::buffer(s, &TX_BUFFER);
            tx[0] = psdu.len() as u8;
            tx[1..1 + psdu.len()].copy_from_slice(psdu);
            s.tx = TxState::Sending;
            s.awaiting = ack;
            s.phase = Phase::RxToTx;
            self.write(TASKS_DISABLE, 1);
            Ok(())
        })
    }

    fn tx_state(&self, take: bool) -> TxState {
        self.state.with(|s| {
            let state = s.tx;
            if take && matches!(state, TxState::AwaitingAck | TxState::Done { .. }) {
                // An acknowledgement after this is too late.
                s.awaiting = None;
                s.tx = TxState::Idle;
            }
            state
        })
    }

    fn receive(&self, buffer: &mut [u8]) -> Option<usize> {
        self.state.with(|s| {
            if s.count == 0 {
                return None;
            }
            let slot = &s.queue[s.head];
            let length = usize::from(slot[0]).min(buffer.len());
            buffer[..length].copy_from_slice(&slot[1..1 + length]);
            s.head = (s.head + 1) % RX_QUEUE;
            s.count -= 1;
            Some(length)
        })
    }

    fn stats(&self) -> RadioStats {
        self.state.with(|s| s.stats)
    }
}

macro_rules! define_nrf5 {
    ($node:ident) => {
        pub mod $node {
            use super::*;
            use crate::ieee802154::Radio;
            use hermes_dt::nodes::$node as node;

            pub static RADIO: Nrf5 = Nrf5::new(node::PARENT::REG_ADDR);
            static API: &'static dyn Radio = &RADIO;
            /// The RADIO's interrupt line and priority, for the kernel to connect `interrupt` to.
            pub const IRQ: u32 = node::PARENT::IRQ;
            pub const IRQ_PRIORITY: u8 = node::PARENT::IRQ_PRIORITY;

            pub fn interrupt() {
                RADIO.on_interrupt();
            }

            hermes_kcore::device_define!(pub DEVICE, node = node, level = PreKernel1, api = &API);
        }

        // There's one RADIO, so one of these at most.
        pub use $node::{IRQ, IRQ_PRIORITY, RADIO, interrupt};
    };
}

hermes_dt::dt_foreach_okay_nordic_nrf_ieee802154!(define_nrf5);
