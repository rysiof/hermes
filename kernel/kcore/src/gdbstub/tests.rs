use super::*;
use std::collections::VecDeque;
use std::vec::Vec;

const BASE: usize = 0x1000;
const SIZE: usize = 0x100;
/// As Arm's: r0 to r15, f0 to f7 and fps not saved, then CPSR.
const LAYOUT: &[Slot] = &[
    Slot::Word(0),
    Slot::Word(1),
    Slot::Word(2),
    Slot::Word(3),
    Slot::Word(4),
    Slot::Word(5),
    Slot::Word(6),
    Slot::Word(7),
    Slot::Word(8),
    Slot::Word(9),
    Slot::Word(10),
    Slot::Word(11),
    Slot::Word(12),
    Slot::Word(13),
    Slot::Word(14),
    Slot::Word(15),
    Slot::Absent(12),
    Slot::Absent(12),
    Slot::Absent(12),
    Slot::Absent(12),
    Slot::Absent(12),
    Slot::Absent(12),
    Slot::Absent(12),
    Slot::Absent(12),
    Slot::Absent(4),
    Slot::Word(16),
];
const PC: usize = 15;
const BKPT: &[u8] = &[0x70, 0x00, 0x20, 0xe1];
const INT3: &[u8] = &[0xcc];

struct Fake {
    frame: [u32; 17],
    memory: Vec<u8>,
    hardware_step: Option<bool>,
    next: [Option<(usize, usize)>; 2],
    code_writes: usize,
}

impl Fake {
    fn new() -> Self {
        let mut frame = [0; 17];
        for (n, word) in frame.iter_mut().enumerate() {
            *word = 0x1111_1111 * (n as u32 % 15) + n as u32;
        }
        frame[PC] = (BASE + 0x40) as u32;
        Self {
            frame,
            memory: (0..SIZE).map(|n| n as u8).collect(),
            hardware_step: None,
            next: [Some((BASE + 0x44, 4)), Some((BASE + 0x80, 4))],
            code_writes: 0,
        }
    }

    fn range(&self, address: usize, len: usize) -> Option<core::ops::Range<usize>> {
        let start = address.checked_sub(BASE)?;
        (start + len <= self.memory.len()).then_some(start..start + len)
    }
}

impl Machine for Fake {
    fn layout(&self) -> &'static [Slot] {
        LAYOUT
    }

    fn frame(&mut self) -> &mut [u32] {
        &mut self.frame
    }

    fn read_memory(&mut self, address: usize, out: &mut [u8]) -> bool {
        let Some(range) = self.range(address, out.len()) else {
            return false;
        };
        out.copy_from_slice(&self.memory[range]);
        true
    }

    fn write_memory(&mut self, address: usize, data: &[u8]) -> bool {
        let Some(range) = self.range(address, data.len()) else {
            return false;
        };
        self.memory[range].copy_from_slice(data);
        true
    }

    fn write_code(&mut self, address: usize, data: &[u8]) -> bool {
        self.code_writes += 1;
        self.write_memory(address, data)
    }

    fn breakpoint(&self, kind: usize) -> Option<&'static [u8]> {
        match kind {
            1 => Some(INT3),
            4 => Some(BKPT),
            _ => None,
        }
    }

    fn set_pc(&mut self, pc: usize) {
        self.frame[PC] = pc as u32;
    }

    fn hardware_step(&mut self, on: bool) -> bool {
        match &mut self.hardware_step {
            Some(state) => {
                *state = on;
                true
            }
            None => false,
        }
    }

    fn next_pcs(&mut self) -> [Option<(usize, usize)>; 2] {
        self.next
    }
}

/// GDB, as far as the stub can tell: what it sends, and an acknowledgement of each packet it's sent.
struct Script {
    input: VecDeque<u8>,
    output: Vec<u8>,
    acks: VecDeque<u8>,
    /// Bytes of a checksum still to come.
    in_checksum: Option<u8>,
    /// How many of the stub's packets to say came wrong, first.
    refuse: usize,
}

impl Script {
    fn new(packets: &[&[u8]]) -> Self {
        let mut input = VecDeque::new();
        for packet in packets {
            input.extend(packet.iter());
        }
        Self {
            input,
            output: Vec::new(),
            acks: VecDeque::new(),
            in_checksum: None,
            refuse: 0,
        }
    }

    /// The packets sent, without their framing, and the acknowledgements, in order.
    fn sent(&self) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        let mut at = 0;
        while at < self.output.len() {
            match self.output[at] {
                b'$' => {
                    let end = at + self.output[at..].iter().position(|b| *b == b'#').unwrap();
                    out.push(self.output[at + 1..end].to_vec());
                    at = end + 3;
                }
                byte => {
                    out.push(std::vec![byte]);
                    at += 1;
                }
            }
        }
        out
    }

    fn replies(&self) -> Vec<Vec<u8>> {
        self.sent().into_iter().filter(|p| p != b"+" && p != b"-").collect()
    }
}

impl Link for Script {
    fn read(&mut self) -> u8 {
        if let Some(ack) = self.acks.pop_front() {
            return ack;
        }
        self.input.pop_front().expect("the stub wanted more than GDB sent")
    }

    fn write(&mut self, byte: u8) {
        self.output.push(byte);
        match self.in_checksum {
            Some(1) => {
                self.in_checksum = None;
                if self.refuse > 0 {
                    self.refuse -= 1;
                    self.acks.push_back(b'-');
                } else {
                    self.acks.push_back(b'+');
                }
            }
            Some(n) => self.in_checksum = Some(n - 1),
            None if byte == b'#' => self.in_checksum = Some(2),
            None => {}
        }
    }
}

fn packet(data: &str) -> Vec<u8> {
    let sum = data.bytes().fold(0u8, |s, b| s.wrapping_add(b));
    std::format!("${data}#{sum:02x}").into_bytes()
}

/// Room for Arm's `g` and `G`, as GDBSTUB_BUF_SZ makes it on Arm.
type TestStub = Stub<350, 4>;

/// Runs one stop with these packets, the last of which should resume.
fn run<const BUF: usize>(stub: &mut Stub<BUF, 4>, machine: &mut Fake, packets: &[&str]) -> Script {
    let packets: Vec<Vec<u8>> = packets.iter().map(|p| packet(p)).collect();
    let refs: Vec<&[u8]> = packets.iter().map(|p| p.as_slice()).collect();
    let mut script = Script::new(&refs);
    stub.trap(machine, &mut script);
    assert!(script.input.is_empty(), "the stub stopped before GDB had finished");
    script
}

fn hex_words(words: &[u32]) -> std::string::String {
    words
        .iter()
        .map(|w| {
            w.to_le_bytes()
                .iter()
                .map(|b| std::format!("{b:02x}"))
                .collect::<std::string::String>()
        })
        .collect()
}

#[test]
fn a_packet_is_acknowledged_only_with_its_checksum_right() {
    let mut stub = TestStub::new();
    let mut machine = Fake::new();
    let mut bad = packet("M1000,1:ff");
    let len = bad.len();
    bad[len - 1] ^= 1;
    let good = packet("?");
    let go = packet("c");
    let mut script = Script::new(&[b"+", &bad, &good, &go]);
    stub.trap(&mut machine, &mut script);
    assert_eq!(
        script.sent(),
        [b"-".to_vec(), b"+".to_vec(), b"S05".to_vec(), b"+".to_vec()]
    );
    // And what it said wasn't done.
    assert_eq!(machine.memory[0], 0);
}

#[test]
fn a_checksum_that_is_not_hex_is_refused() {
    let mut stub = TestStub::new();
    let mut machine = Fake::new();
    let mut script = Script::new(&[b"$?#zz", &packet("?"), &packet("c")]);
    stub.trap(&mut machine, &mut script);
    assert_eq!(script.sent()[0], b"-");
}

#[test]
fn a_packet_too_long_is_refused() {
    let mut stub = Stub::<16, 4>::new();
    let mut machine = Fake::new();
    let long = packet("M1000,8:0102030405060708");
    let mut script = Script::new(&[&long, &packet("c")]);
    stub.trap(&mut machine, &mut script);
    assert_eq!(script.sent()[0], b"-");
    assert_eq!(machine.memory[0], 0);
}

#[test]
fn a_reply_refused_is_sent_again() {
    let mut stub = TestStub::new();
    let mut machine = Fake::new();
    let mut script = Script::new(&[&packet("?"), &packet("c")]);
    // GDB says the first copy of the reply came wrong.
    script.refuse = 1;
    stub.trap(&mut machine, &mut script);
    assert_eq!(script.replies(), [b"S05".to_vec(), b"S05".to_vec()]);
}

#[test]
fn registers_go_in_gdbs_order() {
    let mut stub = TestStub::new();
    let mut machine = Fake::new();
    let script = run(&mut stub, &mut machine, &["g", "c"]);
    let mut expected = hex_words(&machine.frame[..16]);
    expected.push_str(&"x".repeat(8 * 24 + 8));
    expected.push_str(&hex_words(&machine.frame[16..]));
    assert_eq!(script.replies()[0], expected.as_bytes());
}

#[test]
fn registers_are_written_in_gdbs_order_passing_over_xs() {
    let mut stub = TestStub::new();
    let mut machine = Fake::new();
    let before = machine.frame;
    let mut words: Vec<u32> = (0..17).map(|n| 0xa000_0000 + n).collect();
    let mut text = hex_words(&words[..16]);
    // r1 not to be changed.
    text.replace_range(8..16, "xxxxxxxx");
    text.push_str(&"x".repeat(8 * 24 + 8));
    text.push_str(&hex_words(&words[16..]));
    let g = std::format!("G{text}");
    let script = run(&mut stub, &mut machine, &[&g, "c"]);
    assert_eq!(script.replies()[0], b"OK");
    words[1] = before[1];
    assert_eq!(machine.frame.as_slice(), words.as_slice());
}

#[test]
fn one_register() {
    let mut stub = TestStub::new();
    let mut machine = Fake::new();
    let script = run(
        &mut stub,
        &mut machine,
        &["p19", "pf", "p10", "P2=78563412", "p40", "P29=ffffffff", "P10=00", "c"],
    );
    let replies = script.replies();
    assert_eq!(replies[0], hex_words(&[machine.frame[16]]).as_bytes());
    assert_eq!(replies[1], hex_words(&[0x1000 + 0x40]).as_bytes());
    assert_eq!(replies[2], "x".repeat(24).as_bytes());
    assert_eq!(replies[3], b"OK");
    assert_eq!(machine.frame[2], 0x1234_5678);
    assert_eq!(replies[4], b"xxxxxxxx");
    // Ones it hasn't are taken, and nothing's changed.
    assert_eq!(replies[5], b"OK");
    assert_eq!(replies[6], b"OK");
    let mut expected = Fake::new().frame;
    expected[2] = 0x1234_5678;
    assert_eq!(machine.frame, expected);
}

#[test]
fn memory_read_and_written() {
    let mut stub = TestStub::new();
    let mut machine = Fake::new();
    let script = run(
        &mut stub,
        &mut machine,
        &[
            "m1004,4",
            "M1010,3:aabbcc",
            "m1010,4",
            "m2000,4",
            "M10ff,2:0102",
            "m1000,a0",
            "c",
        ],
    );
    let replies = script.replies();
    assert_eq!(replies[0], b"04050607");
    assert_eq!(replies[1], b"OK");
    assert_eq!(replies[2], b"aabbcc13");
    assert_eq!(replies[3], b"E14");
    assert_eq!(replies[4], b"E14");
    // More than one piece.
    let all: std::string::String = machine.memory[..0xa0].iter().map(|b| std::format!("{b:02x}")).collect();
    assert_eq!(replies[5], all.as_bytes());
}

#[test]
fn memory_reads_stop_at_what_a_packet_holds() {
    let mut stub = Stub::<32, 4>::new();
    let mut machine = Fake::new();
    let script = run(&mut stub, &mut machine, &["m1000,40", "c"]);
    assert_eq!(script.replies()[0].len(), 32);
}

#[test]
fn breakpoints_patch_memory_and_restore_it() {
    let mut stub = TestStub::new();
    let mut machine = Fake::new();
    let original = machine.memory.clone();
    let script = run(
        &mut stub,
        &mut machine,
        &["Z0,1020,4", "Z0,1030,1", "Z0,1020,4", "Z0,1040,3", "c"],
    );
    assert_eq!(
        script.replies(),
        [b"OK".to_vec(), b"OK".to_vec(), b"OK".to_vec(), b"E0c".to_vec()]
    );
    assert_eq!(&machine.memory[0x20..0x24], BKPT);
    assert_eq!(machine.memory[0x30], 0xcc);
    assert_eq!(stub.breakpoints.count(), 2);
    let script = run(&mut stub, &mut machine, &["z0,1020,4", "z0,1030,1", "z0,1050,4", "c"]);
    assert_eq!(script.replies()[1..], [b"OK".to_vec(), b"OK".to_vec(), b"OK".to_vec()]);
    assert_eq!(machine.memory, original);
    assert_eq!(stub.breakpoints.count(), 0);
}

#[test]
fn breakpoints_are_few_and_outside_memory_refused() {
    let mut stub = TestStub::new();
    let mut machine = Fake::new();
    let script = run(
        &mut stub,
        &mut machine,
        &[
            "Z0,3000,1",
            "Z0,1000,1",
            "Z0,1001,1",
            "Z0,1002,1",
            "Z0,1003,1",
            "Z0,1004,1",
            "Z1,1000,1",
            "c",
        ],
    );
    let replies = script.replies();
    assert_eq!(replies[0], b"E0c");
    assert_eq!(
        &replies[1..5],
        [b"OK".to_vec(), b"OK".to_vec(), b"OK".to_vec(), b"OK".to_vec()]
    );
    assert_eq!(replies[5], b"E0c");
    // Hardware breakpoints aren't there.
    assert_eq!(replies[6], b"");
}

#[test]
fn detach_takes_every_breakpoint_out() {
    let mut stub = TestStub::new();
    let mut machine = Fake::new();
    let original = machine.memory.clone();
    let packets: Vec<Vec<u8>> = ["Z0,1020,4", "Z0,1030,1", "D"].iter().map(|p| packet(p)).collect();
    let refs: Vec<&[u8]> = packets.iter().map(|p| p.as_slice()).collect();
    let mut script = Script::new(&refs);
    stub.trap(&mut machine, &mut script);
    assert_eq!(script.replies().last().unwrap(), b"OK");
    assert_eq!(machine.memory, original);
    // Nothing's waiting for a stop after that.
    let script = run(&mut stub, &mut machine, &["c"]);
    assert!(script.replies().is_empty());
}

#[test]
fn only_a_stop_gdb_waits_for_is_reported() {
    let mut stub = TestStub::new();
    let mut machine = Fake::new();
    let script = run(&mut stub, &mut machine, &["c"]);
    assert!(script.replies().is_empty());
    let script = run(&mut stub, &mut machine, &["c"]);
    assert_eq!(script.replies(), [b"S05".to_vec()]);
}

#[test]
fn continue_and_step_from_an_address() {
    let mut stub = TestStub::new();
    let mut machine = Fake::new();
    machine.hardware_step = Some(false);
    run(&mut stub, &mut machine, &["c1080"]);
    assert_eq!(machine.frame[PC], 0x1080);
    run(&mut stub, &mut machine, &["s1090"]);
    assert_eq!(machine.frame[PC], 0x1090);
    assert_eq!(machine.hardware_step, Some(true));
}

#[test]
fn a_hardware_step_is_turned_off_at_the_next_stop() {
    let mut stub = TestStub::new();
    let mut machine = Fake::new();
    machine.hardware_step = Some(false);
    run(&mut stub, &mut machine, &["s"]);
    assert_eq!(machine.hardware_step, Some(true));
    assert_eq!(machine.code_writes, 0);
    run(&mut stub, &mut machine, &["c"]);
    assert_eq!(machine.hardware_step, Some(false));
}

#[test]
fn a_step_by_breakpoints_takes_them_out_at_the_next_stop() {
    let mut stub = TestStub::new();
    let mut machine = Fake::new();
    let original = machine.memory.clone();
    run(&mut stub, &mut machine, &["s"]);
    assert_eq!(&machine.memory[0x44..0x48], BKPT);
    assert_eq!(&machine.memory[0x80..0x84], BKPT);
    let script = run(&mut stub, &mut machine, &["m1044,4", "c"]);
    // Gone before GDB looks.
    assert_eq!(script.replies()[1], b"44454647");
    assert_eq!(machine.memory, original);
}

#[test]
fn a_step_leaves_gdbs_own_breakpoints_alone() {
    let mut stub = TestStub::new();
    let mut machine = Fake::new();
    run(&mut stub, &mut machine, &["Z0,1080,4", "s"]);
    run(&mut stub, &mut machine, &["c"]);
    // The step's own at 0x1044 has gone, and GDB's at 0x1080 is still there.
    assert_eq!(machine.memory[0x44], 0x44);
    assert_eq!(&machine.memory[0x80..0x84], BKPT);
}

#[test]
fn queries() {
    let mut stub = TestStub::new();
    let mut machine = Fake::new();
    let script = run(
        &mut stub,
        &mut machine,
        &[
            "qSupported:multiprocess+;swbreak+",
            "qAttached",
            "Hg0",
            "vMustReplyEmpty",
            "X1000,0:",
            "qC",
            "vCont?",
            "c",
        ],
    );
    assert_eq!(
        script.replies(),
        [
            b"PacketSize=15e".to_vec(),
            b"1".to_vec(),
            b"OK".to_vec(),
            b"".to_vec(),
            b"".to_vec(),
            b"".to_vec(),
            b"vCont;c;C;s;S".to_vec()
        ]
    );
}

#[test]
fn bad_arguments() {
    let mut stub = TestStub::new();
    let mut machine = Fake::new();
    let script = run(
        &mut stub,
        &mut machine,
        &[
            "mzz",
            "M1000,2:01",
            "Gzz",
            "P1=12",
            "P40=zz",
            "pq",
            "cq",
            "Z0,10q0,4",
            "c",
        ],
    );
    for reply in script.replies() {
        assert_eq!(reply, b"E01");
    }
    assert_eq!(machine.memory[0], 0);
}

#[test]
fn vcont_continues_and_steps() {
    let mut stub = TestStub::new();
    let mut machine = Fake::new();
    machine.hardware_step = Some(false);
    run(&mut stub, &mut machine, &["vCont;s:1;c"]);
    assert_eq!(machine.hardware_step, Some(true));
    run(&mut stub, &mut machine, &["vCont;c"]);
    assert_eq!(machine.hardware_step, Some(false));
    let script = run(&mut stub, &mut machine, &["vCont;q", "vCont;S05:1"]);
    assert_eq!(script.replies()[1], b"E01");
    assert_eq!(machine.hardware_step, Some(true));
}
