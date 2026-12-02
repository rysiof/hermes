//! Nordic's nRF52 RADIO in its BLE 1M mode, as the link layer's radio: Zephyr's `BT_CTLR` on its nRF5 HAL, in the
//! least that does. Packets go to and from RAM by EasyDMA, as the UARTE's bytes do, header first, as S0 of a byte,
//! a LENGTH of 8 bits and no S1. The radio whitens and checks the CRC itself, as it's told to for each channel.
//!
//! Timing is TIMER0's, at 1 MHz, through the PPI's fixed channels, which no software sits in the way of: CC0
//! enables the radio, by channel 20 to transmit and 21 to receive, its ramp-up early so that it's ready at the
//! time the link layer asked for; channel 22 disables a receiver at CC1 if no address has come, and 26 captures
//! the address's time into CC1 instead, which also stops that; and 27 captures each packet's end into CC2, which
//! the answer at TIFS, 150 µs, is timed from. READY starts and END disables, by SHORTS. TIMER1, started with it,
//! wakes the link layer by CC0's interrupt, as TIMER0 has no CC to spare.
//!
//! Everything's done in the DISABLED interrupt, the end of each packet or listen, and TIMER1's: the link layer is
//! told what happened, and the radio set up for what it says next.

use crate::shared::IrqCell;
use core::cell::UnsafeCell;
use hermes_kcore::bluetooth::ccm::Aes;
use hermes_kcore::bluetooth::controller::Controller;
use hermes_kcore::bluetooth::ll::{self, Action, Air, Config, Step};
use hermes_kcore::bluetooth::pdu::MAX_PDU;
use hermes_kcore::bluetooth::{Address, Instant, chsel};

const TASKS_TXEN: usize = 0x000;
const TASKS_RXEN: usize = 0x004;
const TASKS_DISABLE: usize = 0x010;
const EVENTS_READY: usize = 0x100;
const EVENTS_ADDRESS: usize = 0x104;
const EVENTS_END: usize = 0x10c;
const EVENTS_DISABLED: usize = 0x110;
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
const BASE0: usize = 0x51c;
const PREFIX0: usize = 0x524;
const TXADDRESS: usize = 0x52c;
const RXADDRESSES: usize = 0x530;
const CRCCNF: usize = 0x534;
const CRCPOLY: usize = 0x538;
const CRCINIT: usize = 0x53c;
const RSSISAMPLE: usize = 0x548;
const STATE: usize = 0x550;
const DATAWHITEIV: usize = 0x554;
const MODECNF0: usize = 0x650;
const POWER: usize = 0xffc;

const SHORT_READY_START: u32 = 1 << 0;
const SHORT_END_DISABLE: u32 = 1 << 1;
const SHORT_ADDRESS_RSSISTART: u32 = 1 << 4;
const INT_DISABLED: u32 = 1 << 4;
const MODE_BLE_1MBIT: u32 = 3;
/// LENGTH of 8 bits, S0 of a byte, no S1, an 8-bit preamble.
const PCNF0_BLE: u32 = 8 | 1 << 8;
/// MAXLEN of the longest PDU's payload, a base address of 3 bytes, little-endian, whitened.
const PCNF1_BLE: u32 = (MAX_PDU as u32 - 2) | 3 << 16 | 1 << 25;
/// A CRC of 3 bytes over the PDU but not the access address, by BLE's polynomial, x^24 + x^10 + x^9 + x^6 +
/// x^4 + x^3 + x + 1.
const CRCCNF_BLE: u32 = 3 | 1 << 8;
const CRCPOLY_BLE: u32 = 0x0000_065b;
/// Fast ramp-up, 40 µs each way, and the default carrier while idle.
const MODECNF0_FAST: u32 = 1 | 2 << 8;
const RAMP_UP_US: u32 = 40;
/// STATE's DISABLED.
const STATE_DISABLED: u32 = 0;
/// A frequency on no BLE channel, where the radio waits between packets: see `park`.
const PARKED: u32 = 1;

const TIMER_START: usize = 0x000;
const TIMER_CLEAR: usize = 0x00c;
const TIMER_CAPTURE1: usize = 0x044;
const TIMER_EVENTS_COMPARE0: usize = 0x140;
const TIMER_INTENSET: usize = 0x304;
const TIMER_INTENCLR: usize = 0x308;
const TIMER_MODE: usize = 0x504;
const TIMER_BITMODE: usize = 0x508;
const TIMER_PRESCALER: usize = 0x510;
const TIMER_CC0: usize = 0x540;
const TIMER_CC1: usize = 0x544;
const TIMER_CC2: usize = 0x548;
const TIMER_INT_COMPARE0: u32 = 1 << 16;

const PPI_CHENSET: usize = 0x504;
const PPI_CHENCLR: usize = 0x508;
/// The fixed channels, Table 23 of the nRF52840's product specification.
const PPI_CC0_TXEN: u32 = 1 << 20;
const PPI_CC0_RXEN: u32 = 1 << 21;
const PPI_CC1_DISABLE: u32 = 1 << 22;
const PPI_ADDRESS_CAPTURE1: u32 = 1 << 26;
const PPI_END_CAPTURE2: u32 = 1 << 27;
const PPI_ALL: u32 = PPI_CC0_TXEN | PPI_CC0_RXEN | PPI_CC1_DISABLE | PPI_ADDRESS_CAPTURE1 | PPI_END_CAPTURE2;

const RNG_START: usize = 0x000;
const RNG_STOP: usize = 0x004;
const RNG_EVENTS_VALRDY: usize = 0x100;
const RNG_CONFIG: usize = 0x504;
const RNG_VALUE: usize = 0x508;

const CLOCK_HFCLKSTART: usize = 0x000;
const CLOCK_EVENTS_HFCLKSTARTED: usize = 0x100;

const FICR_DEVICEADDR0: usize = 0x0a4;
const FICR_DEVICEADDR1: usize = 0x0a8;

#[derive(Clone, Copy)]
struct Regs(usize);

impl Regs {
    fn read(self, offset: usize) -> u32 {
        // SAFETY: a register of a peripheral of the devicetree's, at its address.
        unsafe { ((self.0 + offset) as *const u32).read_volatile() }
    }

    fn write(self, offset: usize, value: u32) {
        // SAFETY: as in `read`.
        unsafe { ((self.0 + offset) as *mut u32).write_volatile(value) };
    }
}

/// A packet's place in RAM, which EasyDMA reads from or writes to while the radio's on.
#[repr(C, align(4))]
struct DmaBuffer(UnsafeCell<[u8; MAX_PDU]>);

// SAFETY: only touched under `RADIO`'s lock, with the radio not reading or writing it then: a transmit buffer is
// filled before the radio's started, and a receive buffer read once it's disabled.
unsafe impl Sync for DmaBuffer {}

static TX_BUFFER: DmaBuffer = DmaBuffer(UnsafeCell::new([0; MAX_PDU]));
static RX_BUFFER: DmaBuffer = DmaBuffer(UnsafeCell::new([0; MAX_PDU]));

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Op {
    Idle,
    Transmit,
    /// Listening on `air`, until `deadline` for an address if there is one.
    Receive {
        air: Air,
        deadline: Option<Instant>,
    },
}

/// What the driver's seen of its own timing, for a test to say.
#[derive(Clone, Copy, Default, Debug)]
pub struct Stats {
    pub transmitted: u32,
    pub received: u32,
    pub timeouts: u32,
    /// A start still to come when it was asked for, but too soon for its compare, which was started by hand, late:
    /// an answer at TIFS that the interrupt was too slow for.
    pub late: u32,
    /// Packets handed over with an address sooner after the receiver's start than one could come: Renode's,
    /// which it queues while the radio's off and gives at its next START, and none on the chip.
    pub stale: u32,
}

struct Radio {
    controller: Controller,
    radio: Regs,
    timer: Regs,
    wake_timer: Regs,
    ppi: Regs,
    op: Op,
    wake: Option<Instant>,
    /// When the receiver was turned on.
    rx_enabled: Instant,
    stats: Stats,
}

static RADIO: IrqCell<Option<Radio>> = IrqCell::new(None);
/// Called, with nothing held, when the controller has something for its host.
static NEWS: IrqCell<Option<fn()>> = IrqCell::new(None);

/// The registers' addresses, from the devicetree.
pub struct Peripherals {
    pub radio: usize,
    pub timer: usize,
    pub wake_timer: usize,
    pub ppi: usize,
    pub rng: usize,
    pub clock: usize,
    pub ficr: usize,
    pub ecb: usize,
}

const ECB_TASKS_STARTECB: usize = 0x000;
const ECB_EVENTS_ENDECB: usize = 0x100;
const ECB_EVENTS_ERRORECB: usize = 0x104;
const ECB_ECBDATAPTR: usize = 0x504;

/// The ECB's data, which it reads and writes by EasyDMA: the key, the cleartext, and the ciphertext it writes.
#[repr(C, align(4))]
struct EcbData([u8; 48]);

static ECB_DATA: IrqCell<EcbData> = IrqCell::new(EcbData([0; 48]));

/// AES-128 on the nRF52840's ECB, `key` and `block` most significant byte first: the block cipher the link layer's
/// CCM is made of, docs/DESIGN.md §7.67. Some 7 µs on the chip; at once on Renode, whose model of it is its own.
/// With interrupts held, so that nothing else has the ECB meanwhile.
pub fn ecb_encrypt(ecb: usize, key: &[u8; 16], block: &[u8; 16]) -> [u8; 16] {
    let ecb = Regs(ecb);
    ECB_DATA.with(|d| {
        d.0[..16].copy_from_slice(key);
        d.0[16..32].copy_from_slice(block);
        ecb.write(ECB_ECBDATAPTR, d.0.as_ptr() as u32);
        ecb.write(ECB_EVENTS_ENDECB, 0);
        ecb.write(ECB_EVENTS_ERRORECB, 0);
        ecb.write(ECB_TASKS_STARTECB, 1);
        // An error is only the ECB being stopped, or the RADIO's CCM or AAR having it first, which nothing here does.
        while ecb.read(ECB_EVENTS_ENDECB) == 0 && ecb.read(ECB_EVENTS_ERRORECB) == 0 {}
        let mut out = [0u8; 16];
        out.copy_from_slice(&d.0[32..]);
        out
    })
}

/// Bytes from the RNG, with its bias correction on: what SMP's keys and nonces are made from.
pub fn random_from(rng: usize, out: &mut [u8]) {
    let rng = Regs(rng);
    rng.write(RNG_CONFIG, 1);
    rng.write(RNG_EVENTS_VALRDY, 0);
    rng.write(RNG_START, 1);
    for byte in out.iter_mut() {
        while rng.read(RNG_EVENTS_VALRDY) == 0 {}
        rng.write(RNG_EVENTS_VALRDY, 0);
        *byte = rng.read(RNG_VALUE) as u8;
    }
    rng.write(RNG_STOP, 1);
}

/// Sets the radio and its timers up, and the controller with the chip's own address, which it returns. `news` is
/// called, from an interrupt, when there's something for the host.
pub fn init(p: &Peripherals, csa2: bool, aes: Option<Aes>, max_conn: usize, news: fn()) -> Address {
    let ficr = Regs(p.ficr);
    let address = Address::random_static(ficr.read(FICR_DEVICEADDR0), ficr.read(FICR_DEVICEADDR1) as u16);
    let mut seed = [0u8; 4];
    random_from(p.rng, &mut seed);
    // The radio's clock is the 32 MHz crystal, which takes a while to start.
    let clock = Regs(p.clock);
    clock.write(CLOCK_EVENTS_HFCLKSTARTED, 0);
    clock.write(CLOCK_HFCLKSTART, 1);
    while clock.read(CLOCK_EVENTS_HFCLKSTARTED) == 0 {}

    let radio = Regs(p.radio);
    radio.write(POWER, 1);
    radio.write(MODE, MODE_BLE_1MBIT);
    radio.write(MODECNF0, MODECNF0_FAST);
    radio.write(PCNF0, PCNF0_BLE);
    radio.write(PCNF1, PCNF1_BLE);
    radio.write(CRCCNF, CRCCNF_BLE);
    radio.write(CRCPOLY, CRCPOLY_BLE);
    radio.write(TXADDRESS, 0);
    radio.write(RXADDRESSES, 1);
    radio.write(TXPOWER, 0);
    radio.write(FREQUENCY, PARKED);
    radio.write(INTENSET, INT_DISABLED);

    // Both timers count microseconds from the same start, so they're one clock.
    let (timer, wake_timer) = (Regs(p.timer), Regs(p.wake_timer));
    for t in [timer, wake_timer] {
        t.write(TIMER_MODE, 0);
        t.write(TIMER_BITMODE, 3);
        t.write(TIMER_PRESCALER, 4);
        t.write(TIMER_CLEAR, 1);
    }
    timer.write(TIMER_START, 1);
    wake_timer.write(TIMER_START, 1);
    Regs(p.ppi).write(PPI_CHENCLR, PPI_ALL);

    let config = Config {
        address,
        seed: u32::from_le_bytes(seed),
        csa2,
        aes,
        max_conn,
    };
    NEWS.with(|n| *n = Some(news));
    RADIO.with(|r| {
        *r = Some(Radio {
            controller: Controller::new(config),
            radio,
            timer,
            wake_timer,
            ppi: Regs(p.ppi),
            op: Op::Idle,
            wake: None,
            rx_enabled: Instant(0),
            stats: Stats::default(),
        })
    });
    address
}

fn tell_host(news: bool) {
    if news && let Some(f) = NEWS.with(|n| *n) {
        f();
    }
}

/// Runs `body` on the controller, with the radio's interrupts held off, and then has the radio do whatever the
/// link layer now wants, if it can be interrupted for it.
pub fn with<R>(body: impl FnOnce(&mut Controller, Instant) -> R) -> R {
    let (result, news) = RADIO.with(|r| {
        let r = r.as_mut().expect("the radio's set up");
        let now = r.now();
        let result = body(&mut r.controller, now);
        if r.controller.ll.take_reschedule() && r.interruptible() {
            r.abort();
            let now = r.now();
            let step = r.controller.ll.wake(now);
            r.apply(step);
        }
        (result, r.controller.ll.has_news())
    });
    tell_host(news);
    result
}

pub fn stats() -> Stats {
    RADIO.with(|r| r.as_ref().map(|r| r.stats).unwrap_or_default())
}

/// The RADIO's interrupt: a packet's gone or come, or a receiver gave up.
pub fn on_radio_interrupt() {
    let news = RADIO.with(|r| {
        let Some(r) = r.as_mut() else { return false };
        r.disabled();
        r.controller.ll.has_news()
    });
    tell_host(news);
}

/// TIMER1's interrupt: the link layer's time to be woken.
pub fn on_wake_interrupt() {
    let news = RADIO.with(|r| {
        let Some(r) = r.as_mut() else { return false };
        r.woken();
        r.controller.ll.has_news()
    });
    tell_host(news);
}

impl Radio {
    fn now(&self) -> Instant {
        self.wake_timer.write(TIMER_CAPTURE1, 1);
        Instant(self.wake_timer.read(TIMER_CC1))
    }

    /// Whether what's under way can be cut short for the link layer: nothing, or a listen with no end.
    fn interruptible(&self) -> bool {
        matches!(self.op, Op::Idle | Op::Receive { deadline: None, .. })
    }

    /// Off, by DISABLE, and its interrupt not taken for the end of anything.
    fn abort(&mut self) {
        self.ppi.write(PPI_CHENCLR, PPI_ALL);
        if self.op == Op::Idle {
            return;
        }
        self.radio.write(INTENCLR, INT_DISABLED);
        self.radio.write(TASKS_DISABLE, 1);
        while self.radio.read(EVENTS_DISABLED) == 0 {}
        self.radio.write(EVENTS_DISABLED, 0);
        self.radio.write(INTENSET, INT_DISABLED);
        self.op = Op::Idle;
        self.park();
    }

    /// Between packets the radio's disabled, so on the chip its frequency is nothing to anyone. On Renode, a
    /// disabled radio queues what comes on its channel, to hand over at its next START; on no channel, nothing does.
    fn park(&mut self) {
        self.radio.write(FREQUENCY, PARKED);
    }

    fn tune(&mut self, air: Air) {
        self.radio
            .write(FREQUENCY, u32::from(chsel::frequency_offset(air.channel)));
        self.radio.write(DATAWHITEIV, u32::from(air.channel));
        self.radio.write(BASE0, air.access_address << 8);
        self.radio.write(PREFIX0, air.access_address >> 24);
        self.radio.write(CRCINIT, air.crc_init);
        for e in [EVENTS_READY, EVENTS_ADDRESS, EVENTS_END, EVENTS_DISABLED] {
            self.radio.write(e, 0);
        }
    }

    /// Starts the radio by `task` through `channel` at CC0, ramp-up early for `at`, or at once if that's gone by,
    /// returning when it was started.
    fn arm(&mut self, at: Instant, channel: u32, task: usize) -> Instant {
        let start = at.sub(RAMP_UP_US);
        self.timer.write(TIMER_CC0, start.0);
        self.ppi.write(PPI_CHENSET, channel);
        let now = self.now();
        if start.since(now) < 2 {
            // A compare only fires on the count reaching it, so one already passed never will.
            self.ppi.write(PPI_CHENCLR, channel);
            if self.radio.read(STATE) == STATE_DISABLED && self.radio.read(EVENTS_READY) == 0 {
                self.radio.write(task, 1);
            }
            // Late only if it was still to come: a listen asked for now is just that.
            if at.since(now) > 0 {
                self.stats.late += 1;
            }
            return now;
        }
        start
    }

    fn transmit(&mut self, at: Instant, air: Air) {
        self.ppi.write(PPI_CHENCLR, PPI_ALL);
        self.tune(air);
        let pdu = self.controller.ll.tx_pdu();
        // SAFETY: the radio's disabled, so EasyDMA isn't reading it; see `DmaBuffer`.
        let buffer = unsafe { &mut *TX_BUFFER.0.get() };
        buffer[..pdu.len()].copy_from_slice(pdu);
        self.radio.write(PACKETPTR, buffer.as_ptr() as u32);
        self.radio.write(SHORTS, SHORT_READY_START | SHORT_END_DISABLE);
        self.ppi.write(PPI_CHENSET, PPI_END_CAPTURE2);
        self.op = Op::Transmit;
        self.arm(at, PPI_CC0_TXEN, TASKS_TXEN);
    }

    fn receive(&mut self, at: Instant, air: Air, deadline: Option<Instant>) {
        self.ppi.write(PPI_CHENCLR, PPI_ALL);
        self.tune(air);
        self.radio.write(PACKETPTR, RX_BUFFER.0.get() as u32);
        // On the nRF52840 RSSISTART takes one sample, at the address, so there's no RSSISTOP to short to anything.
        self.radio
            .write(SHORTS, SHORT_READY_START | SHORT_END_DISABLE | SHORT_ADDRESS_RSSISTART);
        if let Some(d) = deadline {
            self.timer.write(TIMER_CC1, d.0);
            self.ppi.write(PPI_CHENSET, PPI_CC1_DISABLE);
        }
        self.ppi.write(PPI_CHENSET, PPI_ADDRESS_CAPTURE1 | PPI_END_CAPTURE2);
        self.op = Op::Receive { air, deadline };
        self.rx_enabled = self.arm(at, PPI_CC0_RXEN, TASKS_RXEN);
    }

    /// Does what the link layer says, and arranges to wake it.
    fn apply(&mut self, mut step: Step) {
        loop {
            match step.action {
                Action::Transmit { at, air } => self.transmit(at, air),
                Action::Receive { at, air, deadline } => self.receive(at, air, deadline),
                Action::Idle => {
                    self.op = Op::Idle;
                    self.park();
                }
            }
            self.wake = step.wake;
            let Some(wake) = step.wake else {
                self.wake_timer.write(TIMER_INTENCLR, TIMER_INT_COMPARE0);
                return;
            };
            self.wake_timer.write(TIMER_CC0, wake.0);
            self.wake_timer.write(TIMER_EVENTS_COMPARE0, 0);
            self.wake_timer.write(TIMER_INTENSET, TIMER_INT_COMPARE0);
            // A wake that's due, or came due while it was set, won't come by the compare.
            let now = self.now();
            if !self.interruptible() || now.is_before(wake) {
                return;
            }
            self.abort();
            step = self.controller.ll.wake(now);
        }
    }

    fn disabled(&mut self) {
        if self.radio.read(EVENTS_DISABLED) == 0 {
            return;
        }
        self.radio.write(EVENTS_DISABLED, 0);
        self.ppi.write(PPI_CHENCLR, PPI_ALL);
        let now = self.now();
        let step = match self.op {
            Op::Idle => return,
            Op::Transmit => {
                self.stats.transmitted += 1;
                let end = Instant(self.timer.read(TIMER_CC2));
                self.controller.ll.transmitted(end, now)
            }
            Op::Receive { air, deadline } => {
                if self.radio.read(EVENTS_END) == 0 {
                    self.stats.timeouts += 1;
                    self.controller.ll.timed_out(now)
                } else {
                    let address = Instant(self.timer.read(TIMER_CC1));
                    if !ll::could_have_heard(self.rx_enabled, address) {
                        // Not a packet this receiver heard: listen on, as if it hadn't come.
                        self.stats.stale += 1;
                        if deadline.is_none_or(|d| now.is_before(d)) {
                            self.receive(now.add(RAMP_UP_US + 10), air, deadline);
                            return;
                        }
                        self.controller.ll.timed_out(now)
                    } else {
                        self.stats.received += 1;
                        let end = Instant(self.timer.read(TIMER_CC2));
                        // SAFETY: the radio's disabled, so EasyDMA's done writing it.
                        let buffer = unsafe { &*RX_BUFFER.0.get() };
                        let len = usize::from(buffer[1]);
                        let fits = len <= MAX_PDU - 2;
                        let crc_ok = fits && self.radio.read(CRCSTATUS) & 1 != 0;
                        let pdu = &buffer[..2 + len.min(MAX_PDU - 2)];
                        // RSSISAMPLE is the magnitude of a level in dBm, which is negative.
                        let rssi = -(self.radio.read(RSSISAMPLE).min(127) as i8);
                        let mut copy = [0u8; MAX_PDU];
                        copy[..pdu.len()].copy_from_slice(pdu);
                        let n = pdu.len();
                        self.controller.ll.received(&copy[..n], crc_ok, rssi, address, end, now)
                    }
                }
            }
        };
        self.apply(step);
    }

    fn woken(&mut self) {
        self.wake_timer.write(TIMER_EVENTS_COMPARE0, 0);
        let Some(wake) = self.wake else { return };
        let now = self.now();
        // A wake that comes during a packet or a bounded listen waits for it to end, which is when the link layer
        // next says what it wants.
        if now.is_before(wake) || !self.interruptible() {
            return;
        }
        self.abort();
        let step = self.controller.ll.wake(now);
        self.apply(step);
    }
}
