//! AHCI against a model of a controller written from the specification: it has to be taken out of legacy mode
//! before its ports mean anything, starts a port's command list only with FIS receive on and the device idle,
//! finds each command by its header and its table, walks the PRDs and counts what it moved, stops at an error
//! with the command still in CI, and gives up what it had when its ST is cleared. A device has the busy bit up
//! from when it's given a command until it's done with it, whatever the controller's been told, and a COMRESET,
//! which has to be a millisecond long, is what gets it out of one: then its link comes up again, some time
//! later, and its first FIS after that. It can be told to be slow to reset, to hold a command back, to move
//! less than asked, to fail, and to never stop, and a device to be slow to answer, or not to come back: what
//! QEMU's never does. And as QEMU's does, to hide that it's busy, and finish a command it was stopped at.

use super::*;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::vec;
use std::vec::Vec;

const BASE: u64 = 0x4000_0000;

/// PxSERR's bit for the link having changed, which holds the first FIS up.
const SERR_EXCHANGED: u32 = 1 << 26;
/// PxIS's for an error on the interface that the controller's gone on from.
const IS_NON_FATAL: u32 = 1 << 26;

std::thread_local! {
    /// A test's own clock, which only pausing moves.
    static CLOCK_MS: Cell<u64> = const { Cell::new(0) };
}

fn clock_ms() -> u64 {
    CLOCK_MS.with(Cell::get)
}

#[derive(Clone, PartialEq, Eq, Debug)]
enum Device {
    Disk {
        bytes: Vec<u8>,
        sector_size: usize,
        lba48: bool,
    },
    Packet,
    /// Something whose first FIS never comes.
    Mute,
}

#[derive(Clone, Default)]
struct ModelPort {
    clb: u64,
    fb: u64,
    is: u32,
    ie: u32,
    cmd: u32,
    tfd: u32,
    sig: u32,
    serr: u32,
    ci: u32,
    device: Option<Device>,
    /// Looks at CMD left before the command list has stopped.
    stopping: Option<u32>,
    /// A command held back: looks left before it's done.
    held: Option<u32>,
    sctl: u32,
    /// Whether the link's up, or else when it comes up, if it's been started.
    up: bool,
    link_at: Option<u64>,
    /// The device's first FIS, sent and not yet taken in.
    first_fis: bool,
    comreset_at: u64,
    /// COMRESETs sent, and whether the device never comes back from one.
    comresets: u32,
    lost_by_reset: bool,
}

/// A command done: its port, its command byte, its address and count, and its PRDs.
type Done = (u8, u8, u64, u32, Vec<(u64, usize)>);

struct Model {
    /// Where the shared memory is.
    base: u64,
    memory: Vec<u8>,
    ghc: u32,
    is: u32,
    implemented: u32,
    cap: u32,
    ports: Vec<ModelPort>,
    /// How many reads of GHC a reset takes, and whether it never ends.
    reset_reads: u32,
    resetting: u32,
    never_resets: bool,
    resets: u32,
    /// How many looks a port takes to stop, and whether it never does while it has a command.
    stop_reads: u32,
    never_stops: bool,
    /// A port whose command list is running after a reset, when it shouldn't be, and doesn't stop.
    runs_from_reset: Option<usize>,
    /// Whether the next command is held back, for this many looks at CI or the memory, and whether every one is.
    hold_next: bool,
    hold_looks: u32,
    fail_next: bool,
    fatal_next: bool,
    short_next: bool,
    non_fatal_next: bool,
    /// How long a link takes to come up.
    link_ms: u64,
    /// A port stopped at a command doesn't say its device is busy, and still finishes it.
    stops_in_name_only: bool,
    /// Commands whose data came after their port was stopped.
    late: u32,
    dirty: bool,
    interrupts: u32,
    flushes: u32,
    /// Each command done, in order.
    done: Vec<Done>,
    issued: u32,
}

fn disk(sectors: usize) -> Device {
    Device::Disk {
        bytes: vec![0; sectors * 512],
        sector_size: 512,
        lba48: true,
    }
}

/// Identify Device's data for a disk, from ACS-3's table of its words.
fn identify_data(sectors: u64, sector_size: usize, lba48: bool) -> [u8; 512] {
    let mut words = [0u16; 256];
    let text = |from: usize, words_long: usize, text: &str, words: &mut [u16; 256]| {
        let mut padded = vec![b' '; 2 * words_long];
        padded[..text.len()].copy_from_slice(text.as_bytes());
        for index in 0..words_long {
            words[from + index] = u16::from(padded[2 * index]) << 8 | u16::from(padded[2 * index + 1]);
        }
    };
    text(10, 10, "MODEL-SERIAL-7", &mut words);
    text(23, 4, "1.5+", &mut words);
    text(27, 20, "A MODEL OF A DISK", &mut words);
    words[49] = 1 << 9 | 1 << 8;
    let short = sectors.min(0x0fff_ffff) as u32;
    words[60] = short as u16;
    words[61] = (short >> 16) as u16;
    words[75] = 31;
    words[76] = 1 << 8;
    if lba48 {
        words[83] = 1 << 14 | 1 << 10;
        for index in 0..4 {
            words[100 + index] = (sectors >> (16 * index)) as u16;
        }
    } else {
        words[83] = 1 << 14;
    }
    if sector_size != 512 {
        words[106] = 1 << 14 | 1 << 12;
        words[117] = (sector_size / 2) as u16;
        words[118] = ((sector_size / 2) >> 16) as u16;
    }
    let mut data = [0; 512];
    for (index, word) in words.iter().enumerate() {
        data[2 * index..2 * index + 2].copy_from_slice(&word.to_le_bytes());
    }
    data
}

impl Model {
    fn new(devices: Vec<Option<Device>>) -> Self {
        let implemented = (1u32 << devices.len()) - 1;
        Self {
            base: BASE,
            memory: vec![0xa5; MEMORY],
            ghc: 0,
            is: 0,
            implemented,
            cap: 1 << 31 | 31 << 8 | (devices.len() as u32 - 1),
            ports: devices
                .into_iter()
                .map(|device| ModelPort {
                    device,
                    tfd: 0x7f,
                    ..ModelPort::default()
                })
                .collect(),
            reset_reads: 3,
            resetting: 0,
            never_resets: false,
            resets: 0,
            stop_reads: 2,
            never_stops: false,
            runs_from_reset: None,
            hold_next: false,
            hold_looks: 0,
            fail_next: false,
            fatal_next: false,
            short_next: false,
            non_fatal_next: false,
            link_ms: 0,
            stops_in_name_only: false,
            late: 0,
            dirty: false,
            interrupts: 0,
            flushes: 0,
            done: Vec::new(),
            issued: 0,
        }
    }

    fn at(&self, address: u64, length: usize) -> usize {
        let offset = address.checked_sub(self.base).expect("below the shared memory") as usize;
        assert!(
            offset + length <= self.memory.len(),
            "{address:#x} past the shared memory"
        );
        offset
    }

    fn word(&self, address: u64) -> u32 {
        let at = self.at(address, 4);
        u32::from_le_bytes(self.memory[at..at + 4].try_into().unwrap())
    }

    fn put(&mut self, address: u64, value: u32) {
        let at = self.at(address, 4);
        self.memory[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }

    fn reset(&mut self) {
        self.ghc = 0;
        self.is = 0;
        self.resets += 1;
        for port in &mut self.ports {
            let device = port.device.take();
            *port = ModelPort {
                device,
                tfd: 0x7f,
                comresets: port.comresets,
                lost_by_reset: port.lost_by_reset,
                ..ModelPort::default()
            };
        }
        if let Some(port) = self.runs_from_reset {
            self.ports[port].cmd = CMD_LIST_RUNNING;
        }
    }

    fn raise(&mut self, port: usize, bits: u32) {
        self.ports[port].is |= bits;
        if self.ports[port].is & self.ports[port].ie != 0 {
            self.is |= 1 << port;
            if self.ghc & GHC_INTERRUPTS != 0 {
                self.interrupts += 1;
            }
        }
    }

    /// The bytes of a transfer, as a controller finds them from the command's PRDs.
    fn prds(&self, table: u64, entries: usize, length: usize) -> Vec<(u64, usize)> {
        let mut found = Vec::new();
        let mut left = length;
        for index in 0..entries {
            let at = table + 0x80 + 16 * index as u64;
            let address = u64::from(self.word(at)) | u64::from(self.word(at + 4)) << 32;
            let count = (self.word(at + 12) & 0x3f_ffff) as usize + 1;
            assert_eq!(address % 2, 0, "a PRD's address has to be even");
            assert_eq!(count % 2, 0, "a PRD's byte count has to be even");
            self.at(address, count);
            found.push((address, count.min(left)));
            left -= count.min(left);
        }
        assert_eq!(left, 0, "the PRDs are {left} bytes short of the transfer");
        found
    }

    /// Does the command in a port's slot 0, as far as it's allowed to.
    fn execute(&mut self, index: usize) {
        let port = self.ports[index].clone();
        let header = port.clb;
        let flags = self.word(header);
        assert_eq!(flags & 0x1f, 5, "a register FIS is five double words");
        let write = flags & 1 << 6 != 0;
        let entries = (flags >> 16) as usize;
        assert_eq!(self.word(header + 4), 0, "the byte count starts at nothing");
        let table = u64::from(self.word(header + 8)) | u64::from(self.word(header + 12)) << 32;
        assert_eq!(table % 128, 0, "a command table is aligned to 128 bytes");
        let at = self.at(table, 20);
        let fis = self.memory[at..at + 20].to_vec();
        assert_eq!(fis[0], 0x27, "a register FIS from the host");
        assert_eq!(fis[1], 0x80, "its command bit, and no port multiplier");
        let lba = fis[4..7]
            .iter()
            .chain(&fis[8..11])
            .rev()
            .fold(0u64, |lba, byte| lba << 8 | u64::from(*byte));
        let count = match u32::from(fis[12]) | u32::from(fis[13]) << 8 {
            0 => 65536,
            count => count,
        };
        if core::mem::take(&mut self.fatal_next) {
            // The controller's failed, and the device is still waiting for the rest of the command.
            self.raise(index, IS_HOST_FATAL);
            return;
        }
        if core::mem::take(&mut self.non_fatal_next) {
            self.raise(index, IS_NON_FATAL);
        }
        let Some(Device::Disk {
            mut bytes,
            sector_size,
            lba48,
        }) = port.device
        else {
            panic!("a command for a port with no disk on it");
        };
        let fail = |model: &mut Self| {
            // The task file's error bit, and the command left in CI.
            model.ports[index].tfd = 0x51 | 0x04 << 8;
            model.raise(index, IS_TASK_FILE);
        };
        if core::mem::take(&mut self.fail_next) {
            return fail(self);
        }
        let mut moved = 0;
        let mut pieces = Vec::new();
        match fis[2] {
            0xec => {
                assert!(!write);
                pieces = self.prds(table, entries, 512);
                let data = identify_data((bytes.len() / sector_size) as u64, sector_size, lba48);
                let (address, length) = pieces[0];
                assert_eq!(length, 512);
                let at = self.at(address, 512);
                self.memory[at..at + 512].copy_from_slice(&data);
                moved = 512;
            }
            0x25 | 0x35 => {
                assert_eq!(fis[7], 0x40, "addressed by block");
                assert_eq!(write, fis[2] == 0x35, "the header's direction is the command's");
                let length = count as usize * sector_size;
                let start = lba as usize * sector_size;
                if !lba48 || start + length > bytes.len() {
                    return fail(self);
                }
                pieces = self.prds(table, entries, length);
                let length = if core::mem::take(&mut self.short_next) {
                    length - sector_size
                } else {
                    length
                };
                for (address, piece) in &pieces {
                    let piece = (*piece).min(length - moved);
                    let at = self.at(*address, piece);
                    if write {
                        bytes[start + moved..start + moved + piece].copy_from_slice(&self.memory[at..at + piece]);
                    } else {
                        self.memory[at..at + piece].copy_from_slice(&bytes[start + moved..start + moved + piece]);
                    }
                    moved += piece;
                }
                self.ports[index].device = Some(Device::Disk {
                    bytes,
                    sector_size,
                    lba48,
                });
            }
            0xea => {
                assert_eq!(entries, 0, "a flush moves nothing");
                self.flushes += 1;
            }
            _ => return fail(self),
        }
        self.put(header + 4, moved as u32);
        self.done.push((index as u8, fis[2], lba, count, pieces));
        self.ports[index].ci &= !1;
        self.ports[index].tfd = 0x50;
        self.raise(index, if fis[2] == 0xec { IS_PIO_SETUP } else { IS_D2H });
    }

    /// Time passing: what was held back gets nearer to done, each time the driver looks at anything.
    fn look(&mut self) {
        for index in 0..self.ports.len() {
            if let Some(left) = self.ports[index].held {
                if left == 0 {
                    self.ports[index].held = None;
                    // A command the port was stopped under is gone, unless the port won't stop.
                    if self.ports[index].ci & 1 != 0 {
                        self.execute(index);
                    } else if self.stops_in_name_only {
                        // Its data, in the buffer whoever has that now.
                        self.memory[layout::DATA..layout::DATA + 512].fill(0xee);
                        self.late += 1;
                    }
                } else {
                    self.ports[index].held = Some(left - 1);
                }
            }
        }
    }

    /// The link coming up, if it's time, and the device's first FIS taken in, if there's nothing in its way: what
    /// the device is, and that it's idle.
    fn link(&mut self, index: usize) {
        let port = &mut self.ports[index];
        if port.link_at.is_some_and(|at| clock_ms() >= at) {
            port.link_at = None;
            port.up = true;
            port.serr |= SERR_EXCHANGED;
            port.tfd |= TFD_BUSY;
            port.first_fis = port.device != Some(Device::Mute);
        }
        if port.first_fis && port.cmd & CMD_FIS_RUNNING != 0 && port.serr & SERR_EXCHANGED == 0 {
            port.first_fis = false;
            port.tfd = 0x50;
            port.sig = match port.device {
                Some(Device::Packet) => SIGNATURE_PACKET,
                _ => SIGNATURE_DISK,
            };
        }
    }

    fn port_read(&mut self, index: usize, register: usize) -> u32 {
        self.link(index);
        let (never_stops, in_name_only) = (self.never_stops, self.stops_in_name_only);
        let port = &mut self.ports[index];
        match register {
            reg::PX_CLB => port.clb as u32,
            reg::PX_CLBU => (port.clb >> 32) as u32,
            reg::PX_FB => port.fb as u32,
            reg::PX_FBU => (port.fb >> 32) as u32,
            reg::PX_IS => port.is,
            reg::PX_IE => port.ie,
            reg::PX_CMD => {
                if let Some(left) = port.stopping {
                    // With a command in hand it finishes it first, however long that is.
                    let busy = never_stops && port.held.is_some();
                    if left == 0 && !busy {
                        port.stopping = None;
                        port.cmd &= !CMD_LIST_RUNNING;
                        port.ci = 0;
                        if !in_name_only {
                            port.held = None;
                        }
                    } else {
                        port.stopping = Some(left.saturating_sub(1));
                    }
                }
                port.cmd
            }
            reg::PX_TFD => port.tfd,
            reg::PX_SIG => port.sig,
            reg::PX_SSTS => {
                if port.up {
                    0x123
                } else {
                    0
                }
            }
            reg::PX_SCTL => port.sctl,
            reg::PX_SERR => port.serr,
            reg::PX_CI => port.ci,
            _ => panic!("read of port register {register:#x}"),
        }
    }

    fn port_write(&mut self, index: usize, register: usize, value: u32) {
        assert_ne!(
            self.ghc & GHC_AHCI,
            0,
            "a port written with the controller in legacy mode"
        );
        let (stop_reads, link_ms) = (self.stop_reads, self.link_ms);
        let port = &mut self.ports[index];
        match register {
            reg::PX_CLB => port.clb = port.clb & !0xffff_ffff | u64::from(value),
            reg::PX_CLBU => port.clb = port.clb & 0xffff_ffff | u64::from(value) << 32,
            reg::PX_FB => port.fb = port.fb & !0xffff_ffff | u64::from(value),
            reg::PX_FBU => port.fb = port.fb & 0xffff_ffff | u64::from(value) << 32,
            reg::PX_IS => port.is &= !value,
            reg::PX_IE => port.ie = value,
            reg::PX_SERR => port.serr &= !value,
            reg::PX_CMD => {
                let was = port.cmd;
                let kept = was & (CMD_LIST_RUNNING | CMD_FIS_RUNNING);
                port.cmd = value & !(CMD_LIST_RUNNING | CMD_FIS_RUNNING) | kept;
                if value & CMD_FIS_RECEIVE != 0 && was & CMD_FIS_RECEIVE == 0 {
                    assert_ne!(port.fb, 0, "FIS receive turned on with nowhere to receive them");
                    assert_eq!(port.fb % 256, 0, "received FISes are aligned to 256 bytes");
                    port.cmd |= CMD_FIS_RUNNING;
                }
                if value & CMD_SPIN_UP != 0 && was & CMD_SPIN_UP == 0 && port.device.is_some() {
                    port.link_at = Some(clock_ms() + link_ms);
                }
                if value & CMD_FIS_RECEIVE == 0 {
                    port.cmd &= !CMD_FIS_RUNNING;
                }
                if value & CMD_START != 0 && was & CMD_START == 0 {
                    assert_ne!(port.cmd & CMD_FIS_RUNNING, 0, "started before FIS receive was on");
                    assert_ne!(port.clb, 0, "started with no command list");
                    assert_eq!(port.clb % 1024, 0, "a command list is aligned to 1 KiB");
                    assert_eq!(port.tfd & 0x88, 0, "started with the device busy");
                    assert!(port.stopping.is_none(), "started again before it had stopped");
                    port.cmd |= CMD_LIST_RUNNING;
                }
                if value & CMD_START == 0 && was & CMD_START != 0 {
                    port.stopping = Some(stop_reads);
                }
            }
            reg::PX_SCTL => {
                assert_eq!(
                    port.cmd & (CMD_START | CMD_LIST_RUNNING),
                    0,
                    "a link reset under a port that's running"
                );
                match (port.sctl & 0xf, value & 0xf) {
                    (0, 1) => {
                        port.comreset_at = clock_ms();
                        // The device lets go of whatever it was at.
                        port.held = None;
                        port.up = false;
                        port.first_fis = false;
                        port.tfd = 0x7f;
                    }
                    (1, 0) => {
                        assert!(clock_ms() > port.comreset_at, "a COMRESET cut short");
                        port.comresets += 1;
                        if port.device.is_some() && !port.lost_by_reset {
                            port.link_at = Some(clock_ms() + link_ms);
                        }
                    }
                    (was, now) => panic!("the link's control taken from {was} to {now}"),
                }
                port.sctl = value;
            }
            reg::PX_CI => {
                assert_ne!(port.cmd & CMD_START, 0, "a command issued to a port that isn't started");
                assert_eq!(port.is & IS_ERRORS, 0, "a command issued over an error not yet cleared");
                assert_eq!(port.ci, 0, "one command at a time");
                assert_eq!(
                    self.is & 1 << index,
                    0,
                    "a command issued with the last one's interrupt not taken"
                );
                assert_eq!(value, 1, "slot 0 and no other");
                assert!(!self.dirty, "a command issued before the memory it's in was settled");
                assert!(
                    self.ports.iter().all(|other| other.held.is_none()),
                    "the table and the buffer given to two commands at once"
                );
                self.issued += 1;
                self.ports[index].ci = 1;
                if !self.stops_in_name_only {
                    self.ports[index].tfd = 0xd0;
                }
                if self.hold_next || self.hold_looks != 0 && self.ports[index].held.is_none() {
                    let looks = if core::mem::take(&mut self.hold_next) {
                        u32::MAX
                    } else {
                        self.hold_looks
                    };
                    self.ports[index].held = Some(looks);
                } else {
                    self.execute(index);
                }
            }
            _ => panic!("write of port register {register:#x}"),
        }
    }

    /// Lets go of a command held back, to be done at the next look.
    fn release(&mut self) {
        for port in &mut self.ports {
            if port.held.is_some() {
                port.held = Some(0);
            }
        }
    }
}

#[derive(Clone)]
struct Handle(Rc<RefCell<Model>>);

impl Regs for Handle {
    fn read(&mut self, offset: usize) -> u32 {
        let mut model = self.0.borrow_mut();
        model.look();
        match offset {
            reg::CAP => model.cap,
            reg::GHC => {
                if model.resetting != 0 && !model.never_resets {
                    model.resetting -= 1;
                    if model.resetting == 0 {
                        model.reset();
                    }
                }
                model.ghc | u32::from(model.resetting != 0)
            }
            reg::IS => model.is,
            reg::PI => model.implemented,
            reg::VS => 0x0001_0301,
            _ => {
                let port = (offset - reg::PORTS) / reg::PORT_SIZE;
                model.port_read(port, offset % reg::PORT_SIZE)
            }
        }
    }

    fn write(&mut self, offset: usize, value: u32) {
        let mut model = self.0.borrow_mut();
        match offset {
            reg::GHC => {
                if value & GHC_RESET != 0 {
                    model.resetting = model.reset_reads;
                } else {
                    model.ghc = value & (GHC_AHCI | GHC_INTERRUPTS);
                }
            }
            reg::IS => {
                // A bit can't be cleared while its port still has something to say.
                let saying = (0..model.ports.len())
                    .filter(|port| model.ports[*port].is & model.ports[*port].ie != 0)
                    .fold(0, |bits, port| bits | 1 << port);
                model.is &= !value | saying;
            }
            _ => {
                let port = (offset - reg::PORTS) / reg::PORT_SIZE;
                model.port_write(port, offset % reg::PORT_SIZE, value);
            }
        }
    }
}

impl SharedMemory for Handle {
    fn base(&self) -> u64 {
        self.0.borrow().base
    }

    fn size(&self) -> usize {
        self.0.borrow().memory.len()
    }

    fn load16(&self, offset: usize) -> u16 {
        self.0.borrow_mut().look();
        let model = self.0.borrow();
        u16::from_le_bytes(model.memory[offset..offset + 2].try_into().unwrap())
    }

    fn load32(&self, offset: usize) -> u32 {
        self.0.borrow_mut().look();
        let model = self.0.borrow();
        u32::from_le_bytes(model.memory[offset..offset + 4].try_into().unwrap())
    }

    fn store16(&mut self, offset: usize, value: u16) {
        let mut model = self.0.borrow_mut();
        model.dirty = true;
        model.memory[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
    }

    fn store32(&mut self, offset: usize, value: u32) {
        let mut model = self.0.borrow_mut();
        model.dirty = true;
        model.memory[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }

    fn read(&self, offset: usize, out: &mut [u8]) {
        self.0.borrow_mut().look();
        let model = self.0.borrow();
        out.copy_from_slice(&model.memory[offset..offset + out.len()]);
    }

    fn write(&mut self, offset: usize, data: &[u8]) {
        let mut model = self.0.borrow_mut();
        model.dirty = true;
        model.memory[offset..offset + data.len()].copy_from_slice(data);
    }

    fn barrier(&self) {
        self.0.borrow_mut().dirty = false;
    }
}

struct Patient {
    each: u32,
    left: u32,
    begun: u32,
}

impl Wait for Patient {
    fn begin(&mut self) {
        self.left = self.each;
        self.begun += 1;
    }

    fn wait(&mut self) -> bool {
        self.left = self.left.saturating_sub(1);
        self.left > 0
    }
}

impl Pause for Patient {
    fn pause_ms(&mut self, ms: u32) {
        CLOCK_MS.with(|clock| clock.set(clock.get() + u64::from(ms)));
    }
}

fn patient() -> Patient {
    Patient {
        each: 50,
        left: 50,
        begun: 0,
    }
}

type Rig = (Ahci<Handle, Handle>, Rc<RefCell<Model>>);

fn rig(model: Model) -> Rig {
    let shared = Rc::new(RefCell::new(model));
    let handle = Handle(shared.clone());
    (Ahci::new(handle.clone(), handle).unwrap(), shared)
}

fn started(model: Model) -> Rig {
    let (mut ahci, shared) = rig(model);
    ahci.start(true, &mut patient()).unwrap();
    (ahci, shared)
}

fn one_disk() -> Rig {
    started(Model::new(vec![Some(disk(4096))]))
}

/// Bytes that are different for each seed: the seed goes in before the multiplication, as added after it
/// only the lowest byte would change, and it's the highest that's taken.
fn pattern(seed: u32, bytes: usize) -> Vec<u8> {
    (0..bytes as u32)
        .map(|i| {
            (i ^ seed.wrapping_mul(0x9e37_79b9))
                .wrapping_mul(2_654_435_761)
                .to_le_bytes()[3]
        })
        .collect()
}

fn disk_bytes(shared: &Rc<RefCell<Model>>, port: usize) -> Vec<u8> {
    match &shared.borrow().ports[port].device {
        Some(Device::Disk { bytes, .. }) => bytes.clone(),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_register_fis_is_its_twenty_bytes() {
    let fis = Command {
        command: 0x25,
        lba: 0x0000_bc9a_7856_3412,
        count: 0x0180,
    }
    .fis();
    assert_eq!(
        fis,
        [
            0x27, 0x80, 0x25, 0, 0x12, 0x34, 0x56, 0x40, 0x78, 0x9a, 0xbc, 0, 0x80, 0x01, 0, 0, 0, 0, 0, 0
        ]
    );
}

#[test]
fn identify_devices_words_say_what_a_disk_is() {
    let drive = identify(3, &identify_data(0x1_2345_6789, 512, true)).unwrap();
    assert_eq!(drive.port, 3);
    assert_eq!(drive.kind, Kind::Disk);
    assert_eq!(drive.sectors, 0x1_2345_6789);
    assert_eq!(drive.sector_size, 512);
    assert_eq!(&drive.serial, b"MODEL-SERIAL-7      ");
    assert_eq!(&drive.firmware, b"1.5+    ");
    assert_eq!(&drive.model[..17], b"A MODEL OF A DISK");
    assert_eq!(drive.queue_depth, 32);
    assert_eq!(identify(0, &identify_data(4096, 4096, true)).unwrap().sector_size, 4096);
    assert_eq!(
        identify(0, &identify_data(4096, 512, false)),
        Err(StorageError::Unsupported)
    );
    // A packet device's answer to Identify Packet Device has its top bit set.
    let mut packet = identify_data(4096, 512, true);
    packet[1] = 0x85;
    assert_eq!(identify(0, &packet), Err(StorageError::Unsupported));
    // As many sectors as 48 bits can address, and one more, whose address would be sector 0's.
    assert_eq!(
        identify(0, &identify_data(1 << 48, 512, true)).unwrap().sectors,
        1 << 48
    );
    for sectors in [(1 << 48) + 1, u64::MAX] {
        assert_eq!(
            identify(0, &identify_data(sectors, 512, true)),
            Err(StorageError::Unsupported)
        );
    }
}

#[test]
fn it_wants_its_memory_whole_and_page_aligned() {
    struct Odd(Handle);
    impl SharedMemory for Odd {
        fn base(&self) -> u64 {
            BASE + 512
        }
        fn size(&self) -> usize {
            self.0.size()
        }
        fn load16(&self, offset: usize) -> u16 {
            self.0.load16(offset)
        }
        fn load32(&self, offset: usize) -> u32 {
            self.0.load32(offset)
        }
        fn store16(&mut self, offset: usize, value: u16) {
            self.0.store16(offset, value)
        }
        fn store32(&mut self, offset: usize, value: u32) {
            self.0.store32(offset, value)
        }
        fn read(&self, offset: usize, out: &mut [u8]) {
            SharedMemory::read(&self.0, offset, out)
        }
        fn write(&mut self, offset: usize, data: &[u8]) {
            SharedMemory::write(&mut self.0, offset, data)
        }
        fn barrier(&self) {
            self.0.barrier()
        }
    }
    let handle = Handle(Rc::new(RefCell::new(Model::new(vec![Some(disk(8))]))));
    assert!(Ahci::new(handle.clone(), Odd(handle.clone())).is_err());
    handle.0.borrow_mut().memory.truncate(MEMORY - 1);
    assert!(Ahci::new(handle.clone(), handle).is_err());
}

#[test]
fn memory_past_4_gib_needs_a_controller_that_can_address_it() {
    let above = |cap: u32, base: u64| {
        let mut model = Model::new(vec![Some(disk(8))]);
        model.base = base;
        model.cap &= cap;
        rig(model)
    };
    // The model finds a command only where the port's registers say, both halves of them.
    let mut sector = [0; 512];
    let (mut ahci, _) = above(u32::MAX, 0x1_4000_0000);
    ahci.start(true, &mut patient()).unwrap();
    ahci.read(0, 0, &mut sector, &mut patient()).unwrap();
    // One of 32 bits, with it all below, up to the last byte, and with any of it above.
    let (mut ahci, _) = above(!CAP_64_BIT, (1 << 32) - MEMORY as u64);
    ahci.start(true, &mut patient()).unwrap();
    for base in [0x1_4000_0000, (1 << 32) - MEMORY as u64 + PAGE as u64] {
        let (mut ahci, shared) = above(!CAP_64_BIT, base);
        assert_eq!(ahci.start(true, &mut patient()), Err(StorageError::Unsupported));
        assert_eq!(shared.borrow().issued, 0);
    }
}

#[test]
fn a_controller_that_failed_to_start_is_no_device_though_a_disk_was_found() {
    let (mut ahci, shared) = rig(Model::new(vec![Some(disk(8)), Some(disk(8))]));
    // The second port's engine is running, and never stops.
    shared.borrow_mut().runs_from_reset = Some(1);
    assert_eq!(ahci.start(true, &mut patient()), Err(StorageError::Timeout));
    assert_eq!(ahci.drive(0).map(|drive| drive.kind), Some(Kind::Disk));
    let mut wait = patient();
    assert_eq!(ahci.read(0, 0, &mut [0; 512], &mut wait), Err(StorageError::NoDevice));
    assert_eq!(ahci.flush(0, &mut wait), Err(StorageError::NoDevice));
    assert_eq!(shared.borrow().issued, 0);
}

#[test]
fn a_link_is_given_time_to_come_up_and_an_empty_port_only_so_much() {
    let mut model = Model::new(vec![Some(disk(4096)), Some(Device::Packet)]);
    model.link_ms = 10;
    let before = clock_ms();
    let (mut ahci, _) = started(model);
    assert_eq!(clock_ms() - before, 20);
    assert_eq!(ahci.drive(0).map(|drive| drive.sectors), Some(4096));
    assert_eq!(ahci.drive(1).map(|drive| drive.kind), Some(Kind::Packet));
    ahci.read(0, 0, &mut [0; 512], &mut patient()).unwrap();
    let before = clock_ms();
    let (ahci, _) = started(Model::new(vec![None, Some(disk(8)), None]));
    assert_eq!(ahci.drives().count(), 1);
    assert_eq!(clock_ms() - before, 2 * u64::from(LINK_MS));
}

#[test]
fn it_is_reset_taken_out_of_legacy_mode_and_its_ports_started_in_order() {
    // The model refuses anything out of order: a port written in legacy mode, started before FIS receive is
    // on or with the device busy, lists and FIS areas misaligned.
    let (ahci, shared) = started(Model::new(vec![Some(disk(4096)), None, Some(Device::Packet)]));
    assert_eq!(shared.borrow().resets, 1);
    assert_eq!(ahci.version(), 0x0001_0301);
    let drives: Vec<Drive> = ahci.drives().collect();
    assert_eq!(drives.len(), 2);
    assert_eq!(
        (drives[0].port, drives[0].kind, drives[0].sectors),
        (0, Kind::Disk, 4096)
    );
    assert_eq!(
        (drives[1].port, drives[1].kind, drives[1].sectors),
        (2, Kind::Packet, 0)
    );
    assert_eq!(ahci.drive(1), None);
    assert_eq!(ahci.drive(9), None);
    let model = shared.borrow();
    assert_ne!(model.ghc & GHC_AHCI, 0);
    // Each port's list and FIS area its own.
    assert_ne!(model.ports[0].clb, model.ports[2].clb);
    assert_eq!(model.ports[0].fb, model.ports[0].clb + 0x400);
    assert_eq!(model.ports[2].clb - model.ports[0].clb, 2 * layout::PORT as u64);
    // Only the disk was asked what it is.
    assert_eq!(model.done.len(), 1);
    assert_eq!((model.done[0].0, model.done[0].1), (0, 0xec));
}

#[test]
fn interrupts_are_asked_for_only_if_theres_a_line() {
    let (_, shared) = one_disk();
    assert_ne!(shared.borrow().ghc & GHC_INTERRUPTS, 0);
    assert_ne!(shared.borrow().ports[0].ie & IS_D2H, 0);
    assert_ne!(shared.borrow().ports[0].ie & IS_TASK_FILE, 0);
    let (mut ahci, shared) = rig(Model::new(vec![Some(disk(4096))]));
    ahci.start(false, &mut patient()).unwrap();
    assert_eq!(shared.borrow().ghc & GHC_INTERRUPTS, 0);
    let mut sector = [0; 512];
    ahci.read(0, 0, &mut sector, &mut patient()).unwrap();
    assert_eq!(shared.borrow().interrupts, 0);
    let (mut ahci, shared) = one_disk();
    let before = shared.borrow().interrupts;
    ahci.read(0, 0, &mut sector, &mut patient()).unwrap();
    assert_eq!(shared.borrow().interrupts, before + 1);
}

#[test]
fn a_reset_that_never_ends_is_given_up_on_and_a_slow_one_waited_for() {
    let mut model = Model::new(vec![Some(disk(8))]);
    model.never_resets = true;
    let (mut ahci, _) = rig(model);
    assert_eq!(ahci.start(true, &mut patient()), Err(StorageError::Timeout));
    let mut sector = [0; 512];
    assert_eq!(
        ahci.read(0, 0, &mut sector, &mut patient()),
        Err(StorageError::NoDevice)
    );
    let mut model = Model::new(vec![Some(disk(8))]);
    model.reset_reads = 40;
    started(model);
}

#[test]
fn patterns_of_different_seeds_are_different() {
    // What every test of whose data is whose rests on.
    assert_ne!(pattern(5, 512), pattern(6, 512));
    assert_ne!(pattern(1, 512)[..16], pattern(2, 512)[..16]);
}

#[test]
fn what_is_written_reads_back_and_reaches_the_disk() {
    let (mut ahci, shared) = one_disk();
    let mut wait = patient();
    for sectors in [1usize, 2, 7, 127, 128, 129, 300] {
        let data = pattern(sectors as u32, sectors * 512);
        ahci.write(0, 100, &data, &mut wait).unwrap();
        assert_eq!(disk_bytes(&shared, 0)[100 * 512..(100 + sectors) * 512], data[..]);
        let mut back = vec![0; data.len()];
        ahci.read(0, 100, &mut back, &mut wait).unwrap();
        assert_eq!(back, data, "{sectors} sectors");
    }
    // And nothing either side of it.
    assert!(disk_bytes(&shared, 0)[..100 * 512].iter().all(|byte| *byte == 0));
    assert!(disk_bytes(&shared, 0)[400 * 512..].iter().all(|byte| *byte == 0));
}

#[test]
fn a_transfer_past_the_buffer_is_several_commands_each_where_the_last_ended() {
    let (mut ahci, shared) = one_disk();
    let data = pattern(3, 300 * 512);
    shared.borrow_mut().done.clear();
    ahci.write(0, 1000, &data, &mut patient()).unwrap();
    let model = shared.borrow();
    let commands: Vec<(u8, u64, u32)> = model.done.iter().map(|done| (done.1, done.2, done.3)).collect();
    assert_eq!(commands, [(0x35, 1000, 128), (0x35, 1128, 128), (0x35, 1256, 44)]);
    // One PRD each, of the buffer and exactly as long as the transfer.
    let buffer = BASE + layout::DATA as u64;
    assert_eq!(model.done[0].4, [(buffer, 65536)]);
    assert_eq!(model.done[2].4, [(buffer, 44 * 512)]);
}

#[test]
fn a_sector_past_the_32nd_bit_of_its_address_is_addressed() {
    let fis = Command {
        command: 0x25,
        lba: 0x0001_0000_0003,
        count: 1,
    }
    .fis();
    assert_eq!(fis[8..11], [0, 1, 0]);
    // And on the model, a disk too small for it refuses, which is a failure and not a hang.
    let (mut ahci, _) = one_disk();
    let mut sector = [0; 512];
    assert_eq!(
        ahci.read(0, 4096, &mut sector, &mut patient()),
        Err(StorageError::OutOfRange)
    );
    assert_eq!(
        ahci.read(0, 4095, &mut [0; 1024], &mut patient()),
        Err(StorageError::OutOfRange)
    );
    assert_eq!(
        ahci.read(0, 0, &mut [0; 100], &mut patient()),
        Err(StorageError::Misaligned)
    );
    ahci.read(0, 4095, &mut sector, &mut patient()).unwrap();
}

#[test]
fn each_ports_disk_is_its_own() {
    let (mut ahci, shared) = started(Model::new(vec![Some(disk(64)), Some(disk(128))]));
    assert_eq!(ahci.drive(1).unwrap().sectors, 128);
    let data = pattern(9, 512);
    ahci.write(1, 5, &data, &mut patient()).unwrap();
    assert!(disk_bytes(&shared, 0).iter().all(|byte| *byte == 0));
    assert_eq!(disk_bytes(&shared, 1)[5 * 512..6 * 512], data[..]);
    let mut back = [0xff; 512];
    ahci.read(0, 5, &mut back, &mut patient()).unwrap();
    assert_eq!(back, [0; 512]);
    assert_eq!(
        ahci.read(0, 100, &mut back, &mut patient()),
        Err(StorageError::OutOfRange)
    );
    ahci.read(1, 100, &mut back, &mut patient()).unwrap();
}

#[test]
fn what_isnt_a_disk_of_512_byte_sectors_is_listed_and_refused() {
    let (mut ahci, shared) = started(Model::new(vec![
        Some(Device::Packet),
        Some(Device::Disk {
            bytes: vec![0; 64 * 4096],
            sector_size: 4096,
            lba48: true,
        }),
        Some(Device::Disk {
            bytes: vec![0; 64 * 512],
            sector_size: 512,
            lba48: false,
        }),
        Some(Device::Mute),
        None,
    ]));
    let mut sector = [0; 512];
    let mut wait = patient();
    assert_eq!(ahci.drive(0).unwrap().kind, Kind::Packet);
    assert_eq!(ahci.read(0, 0, &mut sector, &mut wait), Err(StorageError::Unsupported));
    assert_eq!(ahci.drive(1).unwrap().sector_size, 4096);
    assert_eq!(ahci.read(1, 0, &mut sector, &mut wait), Err(StorageError::Unsupported));
    assert_eq!(ahci.write(1, 0, &sector, &mut wait), Err(StorageError::Unsupported));
    // No 48-bit addresses: a disk, of no size.
    assert_eq!(ahci.drive(2).unwrap().kind, Kind::Disk);
    assert_eq!(ahci.read(2, 0, &mut sector, &mut wait), Err(StorageError::Unsupported));
    assert_eq!(ahci.flush(2, &mut wait), Err(StorageError::Unsupported));
    // Something there that never said what.
    assert_eq!(ahci.drive(3).unwrap().kind, Kind::Other);
    assert_eq!(ahci.read(3, 0, &mut sector, &mut wait), Err(StorageError::Unsupported));
    assert_eq!(ahci.read(4, 0, &mut sector, &mut wait), Err(StorageError::NoDevice));
    // None of which was sent anything but the two disks' Identify.
    assert_eq!(shared.borrow().issued, 2);
}

#[test]
fn a_flush_is_a_command_with_no_data() {
    let (mut ahci, shared) = one_disk();
    ahci.flush(0, &mut patient()).unwrap();
    assert_eq!(shared.borrow().flushes, 1);
    assert_eq!(ahci.flush(1, &mut patient()), Err(StorageError::NoDevice));
}

#[test]
fn a_failed_command_is_a_failure_and_the_port_is_started_again() {
    let (mut ahci, shared) = one_disk();
    let mut sector = [0; 512];
    let mut wait = patient();
    shared.borrow_mut().fail_next = true;
    assert_eq!(ahci.read(0, 0, &mut sector, &mut wait), Err(StorageError::Device));
    assert_eq!(ahci.recoveries(), 1);
    // The model refuses a command over an error not cleared, or to a port not started.
    let data = pattern(1, 512);
    ahci.write(0, 7, &data, &mut wait).unwrap();
    ahci.read(0, 7, &mut sector, &mut wait).unwrap();
    assert_eq!(sector[..], data[..]);
    shared.borrow_mut().fatal_next = true;
    assert_eq!(ahci.write(0, 7, &[0; 512], &mut wait), Err(StorageError::Device));
    ahci.read(0, 7, &mut sector, &mut wait).unwrap();
    assert_eq!(sector[..], data[..]);
    assert_eq!(ahci.recoveries(), 2);
}

#[test]
fn a_device_still_busy_after_a_failure_is_reset_before_its_port_is_started() {
    let (mut ahci, shared) = one_disk();
    let mut sector = [0; 512];
    let mut wait = patient();
    // It reported this one itself, and is idle: no more's needed than the port stopped and started.
    shared.borrow_mut().fail_next = true;
    assert_eq!(ahci.read(0, 0, &mut sector, &mut wait), Err(StorageError::Device));
    assert_eq!(shared.borrow().ports[0].comresets, 0);
    // The controller's own failure, half way through a command. The model refuses a port started with its
    // device busy, a link reset under a running port, and a COMRESET of less than a millisecond.
    shared.borrow_mut().fatal_next = true;
    assert_eq!(ahci.read(0, 0, &mut sector, &mut wait), Err(StorageError::Device));
    assert_eq!(shared.borrow().ports[0].comresets, 1);
    assert_eq!(shared.borrow().ports[0].sctl, 0);
    assert!(!ahci.is_down(0));
    ahci.read(0, 0, &mut sector, &mut wait).unwrap();
}

#[test]
fn an_error_the_controller_went_on_from_is_no_failure() {
    let (mut ahci, shared) = one_disk();
    let data = pattern(8, 512);
    shared.borrow_mut().non_fatal_next = true;
    ahci.write(0, 3, &data, &mut patient()).unwrap();
    assert_eq!(disk_bytes(&shared, 0)[3 * 512..4 * 512], data[..]);
    assert_eq!(ahci.recoveries(), 0);
}

#[test]
fn a_device_that_doesnt_come_back_has_only_its_own_port_down() {
    let (mut ahci, shared) = started(Model::new(vec![Some(disk(64)), Some(disk(64))]));
    let mut sector = [0; 512];
    let mut wait = patient();
    shared.borrow_mut().ports[0].lost_by_reset = true;
    shared.borrow_mut().hold_next = true;
    assert_eq!(ahci.read(0, 0, &mut sector, &mut wait), Err(StorageError::Timeout));
    assert!(ahci.is_down(0));
    assert!(!ahci.waiting_on_stuck());
    // Its port's stopped, so nothing can be sent there, and the buffer's free for the other's commands.
    let issued = shared.borrow().issued;
    assert_eq!(ahci.read(0, 0, &mut sector, &mut wait), Err(StorageError::NoDevice));
    assert_eq!(ahci.flush(0, &mut wait), Err(StorageError::NoDevice));
    assert_eq!(shared.borrow().issued, issued);
    assert_eq!(shared.borrow().ports[0].comresets, 3);
    let data = pattern(2, 512);
    ahci.write(1, 5, &data, &mut wait).unwrap();
    assert_eq!(disk_bytes(&shared, 1)[5 * 512..6 * 512], data[..]);
    // And each command it's asked for is another chance for it.
    shared.borrow_mut().ports[0].lost_by_reset = false;
    ahci.write(0, 5, &data, &mut wait).unwrap();
    assert!(!ahci.is_down(0));
    assert_eq!(disk_bytes(&shared, 0)[5 * 512..6 * 512], data[..]);
    // Starting the controller again is one too.
    shared.borrow_mut().ports[0].lost_by_reset = true;
    shared.borrow_mut().hold_next = true;
    assert_eq!(ahci.read(0, 0, &mut sector, &mut wait), Err(StorageError::Timeout));
    ahci.start(true, &mut wait).unwrap();
    assert!(!ahci.is_down(0) && !ahci.is_down(40));
    ahci.read(0, 0, &mut sector, &mut wait).unwrap();
}

#[test]
fn a_command_done_short_of_what_was_asked_is_a_failure() {
    let (mut ahci, shared) = one_disk();
    shared.borrow_mut().short_next = true;
    let mut two = [0; 1024];
    assert_eq!(ahci.read(0, 0, &mut two, &mut patient()), Err(StorageError::Device));
    ahci.read(0, 0, &mut two, &mut patient()).unwrap();
}

#[test]
fn a_slow_command_is_waited_for_each_with_a_time_of_its_own() {
    let mut model = Model::new(vec![Some(disk(4096))]);
    // Each takes most of one command's time, and three of them more than one's.
    model.hold_looks = 60;
    let (mut ahci, _) = started(model);
    let mut wait = patient();
    let data = pattern(4, 300 * 512);
    ahci.write(0, 0, &data, &mut wait).unwrap();
    let mut back = vec![0; data.len()];
    ahci.read(0, 0, &mut back, &mut wait).unwrap();
    assert_eq!(back, data);
}

#[test]
fn a_command_given_up_on_is_taken_back_before_the_buffer_is_used_again() {
    let (mut ahci, shared) = one_disk();
    let mut wait = patient();
    let original = pattern(5, 512);
    ahci.write(0, 9, &original, &mut wait).unwrap();
    shared.borrow_mut().hold_next = true;
    let mut sector = [0; 512];
    assert_eq!(ahci.read(0, 9, &mut sector, &mut wait), Err(StorageError::Timeout));
    // Its port was stopped, which is the controller giving the command up: nothing's stuck.
    assert!(!ahci.waiting_on_stuck());
    assert_eq!(ahci.recoveries(), 1);
    assert_eq!(shared.borrow().ports[0].ci, 0);
    // So the next write's data is its own, though the read's been let go since.
    shared.borrow_mut().release();
    let other = pattern(6, 512);
    ahci.write(0, 10, &other, &mut wait).unwrap();
    assert_eq!(disk_bytes(&shared, 0)[10 * 512..11 * 512], other[..]);
    assert_eq!(disk_bytes(&shared, 0)[9 * 512..10 * 512], original[..]);
    // Its device was still busy with it, and is only let go of by a reset.
    assert_eq!(shared.borrow().ports[0].comresets, 1);
}

#[test]
fn a_command_given_up_on_is_taken_back_from_a_device_that_doesnt_say_its_busy() {
    let mut model = Model::new(vec![Some(disk(4096)), Some(disk(4096))]);
    model.stops_in_name_only = true;
    let (mut ahci, shared) = started(model);
    let mut wait = patient();
    shared.borrow_mut().hold_next = true;
    let mut sector = [0; 512];
    assert_eq!(ahci.read(0, 9, &mut sector, &mut wait), Err(StorageError::Timeout));
    // What it would have read comes now if ever it does, and the buffer's the other port's.
    shared.borrow_mut().release();
    let other = pattern(6, 512);
    ahci.write(1, 10, &other, &mut wait).unwrap();
    assert_eq!(shared.borrow().late, 0);
    assert_eq!(disk_bytes(&shared, 1)[10 * 512..11 * 512], other[..]);
    ahci.read(0, 9, &mut sector, &mut wait).unwrap();
}

#[test]
fn a_port_that_wont_stop_holds_everything_until_it_has() {
    let mut model = Model::new(vec![Some(disk(4096)), Some(disk(4096))]);
    model.never_stops = true;
    let (mut ahci, shared) = started(model);
    let mut wait = patient();
    let original = pattern(5, 512);
    ahci.write(0, 9, &original, &mut wait).unwrap();
    shared.borrow_mut().hold_next = true;
    let mut sector = [0; 512];
    assert_eq!(ahci.read(0, 9, &mut sector, &mut wait), Err(StorageError::Timeout));
    assert!(ahci.waiting_on_stuck());
    let issued = shared.borrow().issued;
    let buffer = |shared: &Rc<RefCell<Model>>| shared.borrow().memory[layout::TABLE..].to_vec();
    let before = buffer(&shared);
    // Nothing's sent, to this port or the other, and neither the table nor the buffer is touched: the read
    // still has them, and would land on a write's data.
    let other = pattern(6, 512);
    assert_eq!(ahci.write(0, 10, &other, &mut wait), Err(StorageError::Timeout));
    assert_eq!(ahci.write(1, 10, &other, &mut wait), Err(StorageError::Timeout));
    assert_eq!(ahci.read(1, 10, &mut sector, &mut wait), Err(StorageError::Timeout));
    assert_eq!(ahci.flush(1, &mut wait), Err(StorageError::Timeout));
    assert_eq!(shared.borrow().issued, issued);
    assert_eq!(buffer(&shared), before);
    assert!(ahci.waiting_on_stuck());
    // The read comes at last, into the buffer nobody's using, and the port stops.
    shared.borrow_mut().release();
    ahci.write(1, 10, &other, &mut wait).unwrap();
    assert!(!ahci.waiting_on_stuck());
    assert_eq!(disk_bytes(&shared, 1)[10 * 512..11 * 512], other[..]);
    assert!(disk_bytes(&shared, 0)[10 * 512..11 * 512].iter().all(|byte| *byte == 0));
    ahci.read(0, 9, &mut sector, &mut wait).unwrap();
    assert_eq!(sector[..], original[..]);
}

#[test]
fn starting_it_again_takes_back_what_a_port_wouldnt_give_up() {
    let mut model = Model::new(vec![Some(disk(4096))]);
    model.never_stops = true;
    let (mut ahci, shared) = started(model);
    let mut wait = patient();
    shared.borrow_mut().hold_next = true;
    let mut sector = [0; 512];
    assert_eq!(ahci.read(0, 9, &mut sector, &mut wait), Err(StorageError::Timeout));
    assert!(ahci.waiting_on_stuck());
    ahci.start(true, &mut wait).unwrap();
    assert!(!ahci.waiting_on_stuck());
    assert_eq!(shared.borrow().resets, 2);
    ahci.read(0, 9, &mut sector, &mut wait).unwrap();
}
