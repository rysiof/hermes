use super::*;
use std::collections::VecDeque;
use std::vec;
use std::vec::Vec;

const MAC: [u8; 6] = [0x00, 0x00, 0x94, 0x00, 0x83, 0x00];

/// The controller as the LM3S6965's datasheet has it, from its registers: a receive FIFO of 2 KiB holding frames
/// each after its length word, NP counting them, a transmit FIFO that TR sends, and RIS, IACK and IM.
struct Mac {
    ris: u32,
    im: u32,
    rctl: u32,
    tctl: u32,
    thr: u32,
    ia: [u32; 2],
    /// The receive FIFO's words, and how many frames start in it.
    rx: VecDeque<u32>,
    np: u32,
    /// Words left of each frame in the FIFO, by which NP counts down as they're read.
    frames: VecDeque<usize>,
    tx: Vec<u8>,
    sent: Vec<Vec<u8>>,
    /// Whether the last frame is still going, which TR's NEWTX says.
    busy: bool,
    resets: u32,
    absent: bool,
}

const FIFO_BYTES: usize = 2048;

impl Mac {
    fn new() -> Self {
        Self {
            ris: 0,
            im: INT_ALL,
            rctl: RCTL_BADCRC,
            tctl: 0,
            thr: THR_OFF,
            ia: [0; 2],
            rx: VecDeque::new(),
            np: 0,
            frames: VecDeque::new(),
            tx: Vec::new(),
            sent: Vec::new(),
            busy: false,
            resets: 0,
            absent: false,
        }
    }

    /// A frame from the wire, without its check sequence, which the MAC adds to what it keeps.
    fn arrive(&mut self, frame: &[u8]) {
        if self.rctl & RCTL_RXEN == 0 {
            return;
        }
        let length = frame.len() + LENGTH_BYTES + FCS;
        if self.rx.len() * 4 + length.div_ceil(4) * 4 > FIFO_BYTES {
            self.ris |= INT_FOV;
            return;
        }
        let mut bytes = (length as u16).to_le_bytes().to_vec();
        bytes.extend_from_slice(frame);
        bytes.extend_from_slice(&[0xc0, 0xc1, 0xc2, 0xc3]);
        self.push(&bytes);
    }

    /// Words into the receive FIFO as a frame, whatever they say.
    fn push(&mut self, bytes: &[u8]) {
        for chunk in bytes.chunks(4) {
            let mut word = [0; 4];
            word[..chunk.len()].copy_from_slice(chunk);
            self.rx.push_back(u32::from_le_bytes(word));
        }
        self.frames.push_back(bytes.len().div_ceil(4));
        self.np += 1;
        self.ris |= INT_RX;
    }

    fn line(&self) -> bool {
        self.ris & self.im != 0
    }
}

struct MacRegs<'a>(&'a mut Mac);

impl Regs for MacRegs<'_> {
    fn read(&mut self, offset: usize) -> u32 {
        let mac = &mut *self.0;
        if mac.absent {
            return 0;
        }
        match offset {
            RIS_IACK => mac.ris,
            IM => mac.im,
            RCTL => mac.rctl,
            TCTL => mac.tctl,
            DATA => {
                let word = mac.rx.pop_front().expect("read past the receive FIFO");
                let left = mac.frames.front_mut().unwrap();
                *left -= 1;
                if *left == 0 {
                    mac.frames.pop_front();
                    mac.np -= 1;
                }
                word
            }
            IA0 => mac.ia[0],
            IA1 => mac.ia[1],
            THR => mac.thr,
            NP => mac.np,
            TR => u32::from(mac.busy),
            _ => 0,
        }
    }

    fn write(&mut self, offset: usize, value: u32) {
        let mac = &mut *self.0;
        if mac.absent {
            return;
        }
        match offset {
            RIS_IACK => mac.ris &= !value,
            IM => mac.im = value,
            RCTL => {
                if value & RCTL_RSTFIFO != 0 {
                    assert_eq!(value & RCTL_RXEN, 0, "the receive FIFO reset with receiving on");
                    mac.rx.clear();
                    mac.frames.clear();
                    mac.np = 0;
                    mac.resets += 1;
                }
                mac.rctl = value & !RCTL_RSTFIFO;
            }
            TCTL => mac.tctl = value,
            DATA => {
                assert!(mac.tx.len() + 4 <= FIFO_BYTES, "the transmit FIFO overrun");
                mac.tx.extend_from_slice(&value.to_le_bytes());
            }
            IA0 => mac.ia[0] = value,
            IA1 => mac.ia[1] = value,
            THR => mac.thr = value,
            TR if value & TR_NEWTX != 0 => {
                assert_ne!(mac.tctl & TCTL_TXEN, 0, "sent with the transmitter off");
                assert!(!mac.busy, "sent over a frame still going");
                let payload = usize::from(u16::from_le_bytes([mac.tx[0], mac.tx[1]]));
                let frame = mac.tx[2..2 + 14 + payload].to_vec();
                mac.sent.push(frame);
                mac.tx.clear();
                mac.ris |= INT_TXEMP;
            }
            _ => {}
        }
    }
}

fn frame(length: usize, seed: u8) -> Vec<u8> {
    (0..length)
        .map(|i| (i as u8).wrapping_mul(29).wrapping_add(seed))
        .collect()
}

fn started(mac: &mut Mac) -> Stellaris<MacRegs<'_>> {
    Stellaris::start(MacRegs(mac), MAC).unwrap()
}

#[test]
fn starting_gives_it_the_address_and_turns_it_on_both_ways() {
    let mut mac = Mac::new();
    mac.rx.push_back(0xdead);
    mac.np = 1;
    let driver = started(&mut mac);
    assert_eq!(driver.mac(), MAC);
    drop(driver);
    assert_eq!(mac.ia, [0x0094_0000, 0x0083]);
    assert_eq!(mac.tctl, TCTL_TXEN | TCTL_PADEN | TCTL_CRC | TCTL_DUPLEX);
    assert_eq!(mac.rctl, RCTL_RXEN | RCTL_AMUL | RCTL_BADCRC);
    assert_eq!(mac.im, INTERRUPTS);
    assert_eq!(mac.thr, THR_OFF);
    // What was left from before is gone.
    assert_eq!(mac.np, 0);
    assert!(mac.rx.is_empty());
}

#[test]
fn an_address_already_given_is_kept() {
    let given = [0x52, 0x54, 0x00, 0x12, 0x34, 0x56];
    let mut mac = Mac::new();
    mac.ia = [0x1200_5452, 0x5634];
    let driver = started(&mut mac);
    assert_eq!(driver.mac(), given);
    drop(driver);
    assert_eq!(mac.ia, [0x1200_5452, 0x5634]);
}

#[test]
fn a_controller_that_is_not_there_or_an_unusable_address_does_not_start() {
    let mut mac = Mac::new();
    mac.absent = true;
    assert_eq!(
        Stellaris::start(MacRegs(&mut mac), MAC).err(),
        Some(StartError::NotResponding)
    );
    let mut mac = Mac::new();
    assert_eq!(
        Stellaris::start(MacRegs(&mut mac), [1, 0, 0, 0, 0, 0]).err(),
        Some(StartError::NotResponding)
    );
}

#[test]
fn frames_go_out_whole_and_every_length_survives() {
    let mut mac = Mac::new();
    let mut driver = started(&mut mac);
    let mut expected = Vec::new();
    for length in (MIN_FRAME..=MAX_FRAME)
        .step_by(41)
        .chain([MIN_FRAME + 1, MIN_FRAME + 2, MIN_FRAME + 3, MAX_FRAME])
    {
        let frame = frame(length, length as u8);
        driver.send(&frame).unwrap();
        expected.push(frame);
    }
    assert_eq!(driver.send(&frame(MIN_FRAME - 1, 0)), Err(FrameError::BadLength));
    assert_eq!(driver.send(&frame(MAX_FRAME + 1, 0)), Err(FrameError::BadLength));
    drop(driver);
    assert_eq!(mac.sent, expected);
}

#[test]
fn a_frame_still_going_is_waited_for_rather_than_written_over() {
    let mut mac = Mac::new();
    let mut driver = started(&mut mac);
    driver.regs().0.busy = true;
    assert_eq!(driver.send(&frame(60, 1)), Err(FrameError::Full));
    driver.regs().0.busy = false;
    driver.send(&frame(60, 2)).unwrap();
    drop(driver);
    assert_eq!(mac.sent, vec![frame(60, 2)]);
}

#[test]
fn frames_come_in_whole_without_their_check_sequence_and_in_order() {
    let mut mac = Mac::new();
    let mut driver = started(&mut mac);
    let lengths = [
        MIN_FRAME,
        MIN_FRAME + 1,
        MIN_FRAME + 2,
        MIN_FRAME + 3,
        60,
        61,
        333,
        MAX_FRAME,
    ];
    let mut buffer = [0; MAX_FRAME];
    for (i, &length) in lengths.iter().enumerate() {
        driver.regs().0.arrive(&frame(length, i as u8));
        assert_eq!(driver.receive(&mut buffer), Ok(Some(length)));
        assert_eq!(&buffer[..length], &frame(length, i as u8)[..]);
    }
    // Several waiting at once, as an interrupt finds them.
    for i in 0..3 {
        driver.regs().0.arrive(&frame(100 + i, i as u8));
    }
    for i in 0..3 {
        assert_eq!(driver.receive(&mut buffer), Ok(Some(100 + i)));
        assert_eq!(&buffer[..100 + i], &frame(100 + i, i as u8)[..]);
    }
    assert_eq!(driver.receive(&mut buffer), Ok(None));
    assert_eq!(driver.counts().received, lengths.len() as u32 + 3);
}

#[test]
fn a_frame_too_big_for_the_buffer_is_dropped_whole_and_the_next_is_whole() {
    let mut mac = Mac::new();
    let mut driver = started(&mut mac);
    driver.regs().0.arrive(&frame(200, 1));
    driver.regs().0.arrive(&frame(50, 2));
    let mut small = [0; 64];
    assert_eq!(driver.receive(&mut small), Err(FrameError::TooSmall));
    assert_eq!(driver.receive(&mut small), Ok(Some(50)));
    assert_eq!(&small[..50], &frame(50, 2)[..]);
    assert_eq!(driver.counts().dropped, 1);
}

#[test]
fn a_length_no_frame_can_have_empties_the_fifo_rather_than_being_believed() {
    for bad in [
        0u16,
        3,
        (LENGTH_BYTES + MIN_FRAME + FCS - 1) as u16,
        (LENGTH_BYTES + MAX_FRAME + FCS + 1) as u16,
        0xffff,
    ] {
        let mut mac = Mac::new();
        let mut driver = started(&mut mac);
        let mut words = bad.to_le_bytes().to_vec();
        words.extend_from_slice(&[0x55; 30]);
        driver.regs().0.push(&words);
        driver.regs().0.arrive(&frame(80, 3));
        let mut buffer = [0; MAX_FRAME + 64];
        assert_eq!(driver.receive(&mut buffer), Ok(None), "length {bad}");
        assert_eq!(driver.resyncs, 1);
        assert_eq!(driver.counts().dropped, 1);
        drop(driver);
        assert_eq!(mac.np, 0);
        assert!(mac.rx.is_empty());
        assert_eq!(mac.resets, 2);
        // Receiving is back on, and the next frame is whole.
        mac.arrive(&frame(70, 4));
        let mut driver = Stellaris {
            regs: MacRegs(&mut mac),
            mac: MAC,
            counts: Counts::default(),
            resyncs: 0,
        };
        assert_eq!(driver.receive(&mut buffer), Ok(Some(70)));
        assert_eq!(&buffer[..70], &frame(70, 4)[..]);
    }
}

#[test]
fn its_interrupt_is_taken_for_what_it_asked_and_acknowledged() {
    let mut mac = Mac::new();
    let mut driver = started(&mut mac);
    driver.regs().0.arrive(&frame(60, 0));
    assert!(driver.regs().0.line());
    assert_eq!(take_interrupt(driver.regs()), INT_RX);
    assert!(!driver.regs().0.line());
    // What it didn't ask for isn't its interrupt.
    driver.regs().0.ris |= INT_TXEMP;
    assert_eq!(take_interrupt(driver.regs()), 0);
    // A frame lost to a full FIFO is.
    for _ in 0..2 {
        driver.regs().0.arrive(&frame(MAX_FRAME, 1));
    }
    assert_eq!(take_interrupt(driver.regs()) & INT_FOV, INT_FOV);
}
