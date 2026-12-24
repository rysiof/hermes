//! A model of a TPM 2.0 behind the TIS's FIFO interface, written from the two specifications and not from
//! the driver: the interface's states, Idle, Ready, Reception, Execution and Completion, with what each
//! allows; and behind it Startup, Shutdown, GetCapability, GetRandom, PCR_Extend and PCR_Read, parsed strictly,
//! with PCRs that really are extended. It panics at what a driver must never do, and can be told to
//! misbehave the ways a TPM or the wire to it can.

use super::tis::{TisBus, access, reg, sts};
use crate::mavlink::sha256::sha256;
use std::cell::RefCell;
use std::rc::Rc;
use std::vec;
use std::vec::Vec;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State {
    Idle,
    Ready,
    Reception,
    Execution,
    Completion,
}

pub struct Model {
    /// What every byte reads as if there's no TPM there, and how many times it's been looked for.
    pub absent: Option<u8>,
    pub looks_at_nothing: u32,
    pub interface_version: u32,
    /// Reads of ACCESS before it's valid, and before a requested locality is given.
    pub valid_after: u32,
    pub grant_after: u32,
    pub never_grants: bool,
    pub active: bool,
    requested: Option<u32>,
    pub int_enable: u32,
    pub state: State,
    /// The most the FIFO takes or gives between looks at STS.
    pub burst: usize,
    allowance: usize,
    command: Vec<u8>,
    response: Vec<u8>,
    given: usize,
    /// Looks at STS a command takes to run, and whether it never finishes.
    pub execution_looks: u32,
    running: u32,
    pub never_finishes: bool,
    /// Looks at STS before `commandReady` is seen to have taken.
    pub ready_after: u32,
    readying: u32,
    pub started: bool,
    pub pcrs: [[u8; 32]; 24],
    pub saved: Option<[[u8; 32]; 24]>,
    pub random_counter: u8,
    /// How many bytes GetRandom gives at most, and whether it gives one more than asked.
    pub random_limit: usize,
    pub random_overflows: bool,
    /// Ways to misbehave, each for the next command only.
    pub expects_more: bool,
    pub expects_less: bool,
    pub response_longer_than_said: bool,
    pub response_shorter_than_said: bool,
    pub claim_length: Option<u32>,
    pub corrupt: Option<(usize, u8)>,
    pub wrong_tag: bool,
    /// Every command run, whole.
    pub commands: Vec<Vec<u8>>,
    pub cancelled: u32,
    pub releases: u32,
}

impl Model {
    pub fn new() -> Self {
        Self {
            absent: None,
            looks_at_nothing: 0,
            interface_version: 3,
            valid_after: 2,
            grant_after: 2,
            never_grants: false,
            active: false,
            requested: None,
            int_enable: 1 << 31 | 0xf,
            state: State::Idle,
            burst: 7,
            allowance: 0,
            command: Vec::new(),
            response: Vec::new(),
            given: 0,
            execution_looks: 3,
            running: 0,
            never_finishes: false,
            ready_after: 1,
            readying: 0,
            started: false,
            pcrs: [[0; 32]; 24],
            saved: None,
            random_counter: 1,
            random_limit: 32,
            random_overflows: false,
            expects_more: false,
            expects_less: false,
            response_longer_than_said: false,
            response_shorter_than_said: false,
            claim_length: None,
            corrupt: None,
            wrong_tag: false,
            commands: Vec::new(),
            cancelled: 0,
            releases: 0,
        }
    }

    /// How long the command says it is, once enough of it has come to say.
    fn claimed(&self) -> Option<usize> {
        let mut length =
            (self.command.len() >= 6).then(|| u32::from_be_bytes(self.command[2..6].try_into().unwrap()) as usize)?;
        if self.expects_more {
            length += 1;
        }
        if self.expects_less {
            length -= 1;
        }
        Some(length)
    }

    fn expect(&self) -> bool {
        self.state == State::Reception && self.claimed().is_none_or(|length| self.command.len() < length)
    }

    fn error(code: u32) -> Vec<u8> {
        let mut response = vec![0x80, 0x01, 0, 0, 0, 10];
        response.extend(code.to_be_bytes());
        response
    }

    fn ok(tag: u16, body: &[u8]) -> Vec<u8> {
        let mut response = tag.to_be_bytes().to_vec();
        response.extend((10 + body.len() as u32).to_be_bytes());
        response.extend(0u32.to_be_bytes());
        response.extend(body);
        response
    }

    /// The TPM itself: part 3's commands, each parsed to its last byte.
    fn execute(&mut self, command: &[u8]) -> Vec<u8> {
        const RC_INITIALIZE: u32 = 0x100;
        const RC_COMMAND_SIZE: u32 = 0x142;
        const RC_BAD_TAG: u32 = 0x1e;
        const RC_COMMAND_CODE: u32 = 0x143;
        const RC_VALUE: u32 = 0x084;
        const RC_AUTH_MISSING: u32 = 0x125;
        if command.len() < 10 {
            return Self::error(RC_COMMAND_SIZE);
        }
        let tag = u16::from_be_bytes(command[0..2].try_into().unwrap());
        let size = u32::from_be_bytes(command[2..6].try_into().unwrap()) as usize;
        let code = u32::from_be_bytes(command[6..10].try_into().unwrap());
        if tag != 0x8001 && tag != 0x8002 {
            return Self::error(RC_BAD_TAG);
        }
        if size != command.len() {
            return Self::error(RC_COMMAND_SIZE);
        }
        let body = &command[10..];
        if code == 0x144 {
            if tag != 0x8001 || body.len() != 2 {
                return Self::error(RC_COMMAND_SIZE);
            }
            if self.started {
                return Self::error(RC_INITIALIZE);
            }
            match (u16::from_be_bytes([body[0], body[1]]), self.saved.take()) {
                (0, _) => self.pcrs = [[0; 32]; 24],
                (1, Some(saved)) => self.pcrs = saved,
                _ => return Self::error(RC_VALUE),
            }
            self.started = true;
            return Self::ok(0x8001, &[]);
        }
        if !self.started {
            return Self::error(RC_INITIALIZE);
        }
        match code {
            0x145 => {
                if tag != 0x8001 || body.len() != 2 {
                    return Self::error(RC_COMMAND_SIZE);
                }
                match u16::from_be_bytes([body[0], body[1]]) {
                    0 => self.saved = None,
                    1 => self.saved = Some(self.pcrs),
                    _ => return Self::error(RC_VALUE),
                }
                Self::ok(0x8001, &[])
            }
            0x17a => {
                if tag != 0x8001 || body.len() != 12 {
                    return Self::error(RC_COMMAND_SIZE);
                }
                if body[..12] != [0, 0, 0, 6, 0, 0, 1, 5, 0, 0, 0, 1] {
                    return Self::error(RC_VALUE);
                }
                Self::ok(0x8001, &[1, 0, 0, 0, 6, 0, 0, 0, 1, 0, 0, 1, 5, b'M', b'O', b'D', b'L'])
            }
            0x17b => {
                if tag != 0x8001 || body.len() != 2 {
                    return Self::error(RC_COMMAND_SIZE);
                }
                let asked = usize::from(u16::from_be_bytes([body[0], body[1]]));
                let given = asked.min(self.random_limit) + usize::from(self.random_overflows);
                let mut out = (given as u16).to_be_bytes().to_vec();
                for _ in 0..given {
                    out.push(self.random_counter);
                    self.random_counter = self.random_counter.wrapping_mul(31).wrapping_add(7);
                }
                Self::ok(0x8001, &out)
            }
            0x17e => {
                if tag != 0x8001 || body.len() != 10 {
                    return Self::error(RC_COMMAND_SIZE);
                }
                if body[..4] != [0, 0, 0, 1] || body[6] != 3 {
                    return Self::error(RC_VALUE);
                }
                let mut out = 77u32.to_be_bytes().to_vec();
                if body[4..6] != [0, 0x0b] {
                    // A bank it hasn't got: nothing selected, and no digests.
                    out.extend([0, 0, 0, 1, body[4], body[5], 3, 0, 0, 0, 0, 0, 0, 0]);
                    return Self::ok(0x8001, &out);
                }
                let selected: Vec<usize> = (0..24).filter(|pcr| body[7 + pcr / 8] & 1 << (pcr % 8) != 0).collect();
                out.extend(body);
                out.extend((selected.len() as u32).to_be_bytes());
                for pcr in selected {
                    out.extend([0, 32]);
                    out.extend(self.pcrs[pcr]);
                }
                Self::ok(0x8001, &out)
            }
            0x182 => {
                if tag != 0x8002 {
                    return Self::error(RC_AUTH_MISSING);
                }
                // The handle, the authorization area's size and the password session, empty.
                if body.len() < 17 || body[4..17] != [0, 0, 0, 9, 0x40, 0, 0, 9, 0, 0, 0, 0, 0] {
                    return Self::error(RC_VALUE);
                }
                let pcr = u32::from_be_bytes(body[0..4].try_into().unwrap()) as usize;
                let digests = &body[17..];
                if pcr >= 24 || digests.len() != 38 || digests[..6] != [0, 0, 0, 1, 0, 0x0b] {
                    return Self::error(RC_VALUE);
                }
                self.pcrs[pcr] = sha256(&[&self.pcrs[pcr], &digests[6..]]);
                Self::ok(0x8002, &[0, 0, 0, 0, 0, 0, 0, 0, 0])
            }
            _ => Self::error(RC_COMMAND_CODE),
        }
    }

    fn finish(&mut self) {
        let command = core::mem::take(&mut self.command);
        let mut response = self.execute(&command);
        self.commands.push(command);
        if let Some(length) = self.claim_length.take() {
            response[2..6].copy_from_slice(&length.to_be_bytes());
        }
        if let Some((at, value)) = self.corrupt.take() {
            response[at] ^= value;
        }
        if core::mem::take(&mut self.wrong_tag) {
            response[1] ^= 3;
        }
        if core::mem::take(&mut self.response_longer_than_said) {
            response.push(0xee);
        }
        if core::mem::take(&mut self.response_shorter_than_said) {
            response.pop();
        }
        self.response = response;
        self.given = 0;
        self.state = State::Completion;
    }
}

#[derive(Clone)]
pub struct Handle(pub Rc<RefCell<Model>>);

impl TisBus for Handle {
    fn read8(&mut self, offset: usize) -> u8 {
        let mut model = self.0.borrow_mut();
        if let Some(floats) = model.absent {
            model.looks_at_nothing += 1;
            return floats;
        }
        match offset {
            reg::ACCESS => {
                if model.valid_after != 0 {
                    model.valid_after -= 1;
                    return 0;
                }
                if let Some(left) = model.requested {
                    if left == 0 && !model.never_grants {
                        model.requested = None;
                        model.active = true;
                    } else {
                        model.requested = Some(left.saturating_sub(1));
                    }
                }
                access::VALID
                    | if model.active { access::ACTIVE_LOCALITY } else { 0 }
                    | if model.requested.is_some() {
                        access::REQUEST_USE
                    } else {
                        0
                    }
            }
            reg::DATA_FIFO => {
                assert!(model.active, "the FIFO read without the locality");
                assert_eq!(model.state, State::Completion, "the FIFO read with no response in it");
                assert!(model.given < model.response.len(), "the FIFO read past the response");
                assert!(model.allowance > 0, "more read than the burst count said");
                model.allowance -= 1;
                model.given += 1;
                model.response[model.given - 1]
            }
            reg::RID => 0x4e,
            _ => panic!("byte read of {offset:#x}"),
        }
    }

    fn write8(&mut self, offset: usize, value: u8) {
        let mut model = self.0.borrow_mut();
        if model.absent.is_some() {
            return;
        }
        match offset {
            reg::ACCESS => {
                assert_eq!(model.valid_after, 0, "ACCESS written before it was valid");
                if value == access::REQUEST_USE {
                    model.requested = Some(model.grant_after);
                } else if value == access::ACTIVE_LOCALITY {
                    model.active = false;
                    model.state = State::Idle;
                    model.releases += 1;
                } else {
                    panic!("ACCESS written {value:#x}");
                }
            }
            reg::DATA_FIFO => {
                assert!(model.active, "the FIFO written without the locality");
                assert!(
                    matches!(model.state, State::Ready | State::Reception),
                    "the FIFO written in {:?}",
                    model.state
                );
                assert!(
                    model.readying == 0,
                    "the FIFO written before commandReady was seen to take"
                );
                if model.state == State::Reception {
                    assert!(model.expect(), "a byte written that the TPM didn't expect");
                }
                assert!(model.allowance > 0, "more written than the burst count said");
                model.allowance -= 1;
                model.state = State::Reception;
                model.command.push(value);
            }
            _ => panic!("byte write of {offset:#x}"),
        }
    }

    fn read32(&mut self, offset: usize) -> u32 {
        let mut model = self.0.borrow_mut();
        if let Some(floats) = model.absent {
            model.looks_at_nothing += 1;
            return u32::from_ne_bytes([floats; 4]);
        }
        match offset {
            reg::DID_VID => 0x0001_1014,
            reg::INTF_CAPABILITY => model.interface_version << 28 | 0xff,
            reg::INT_ENABLE => model.int_enable,
            reg::STS => {
                if !model.active {
                    return 0;
                }
                model.readying = model.readying.saturating_sub(1);
                if model.readying != 0 {
                    return 0;
                }
                model.allowance = model.burst;
                match model.state {
                    State::Idle => sts::VALID,
                    State::Ready => sts::VALID | sts::COMMAND_READY | (model.burst as u32) << 8,
                    State::Reception => {
                        // Until it knows the length it doesn't know whether it expects more.
                        let valid = if model.claimed().is_some() { sts::VALID } else { 0 };
                        let expect = if model.expect() { sts::EXPECT } else { 0 };
                        valid | expect | (model.burst as u32) << 8
                    }
                    State::Execution => {
                        if !model.never_finishes {
                            if model.running == 0 {
                                model.finish();
                                return sts::VALID
                                    | sts::DATA_AVAIL
                                    | (model.burst.min(model.response.len()) as u32) << 8;
                            }
                            model.running -= 1;
                        }
                        0
                    }
                    State::Completion => {
                        let left = model.response.len() - model.given;
                        model.allowance = model.burst.min(left);
                        let avail = if left != 0 { sts::DATA_AVAIL } else { 0 };
                        sts::VALID | avail | (model.allowance as u32) << 8
                    }
                }
            }
            _ => panic!("read of {offset:#x}"),
        }
    }

    fn write32(&mut self, offset: usize, value: u32) {
        let mut model = self.0.borrow_mut();
        if model.absent.is_some() {
            return;
        }
        match offset {
            reg::INT_ENABLE => model.int_enable = value,
            reg::STS => {
                assert!(model.active, "STS written without the locality");
                match value {
                    sts::COMMAND_READY => {
                        match model.state {
                            State::Idle => model.state = State::Ready,
                            State::Ready => {}
                            State::Execution => {
                                model.cancelled += 1;
                                model.state = State::Idle;
                            }
                            State::Reception => {
                                model.state = State::Idle;
                                model.expects_more = false;
                                model.expects_less = false;
                            }
                            State::Completion => model.state = State::Idle,
                        }
                        model.command.clear();
                        model.response.clear();
                        model.given = 0;
                        model.allowance = 0;
                        model.readying = model.ready_after;
                    }
                    sts::GO => {
                        assert_eq!(model.state, State::Reception, "tpmGo with no command");
                        assert!(!model.expect(), "tpmGo with the TPM still expecting more");
                        model.state = State::Execution;
                        model.running = model.execution_looks;
                    }
                    _ => panic!("STS written {value:#x}"),
                }
            }
            _ => panic!("write of {offset:#x}"),
        }
    }
}
