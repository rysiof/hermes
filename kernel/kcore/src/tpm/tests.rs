//! The TPM's commands and the TIS under them, against the model.

use super::model::{Handle, Model, State};
use super::tis::Tis;
use super::*;
use crate::mavlink::sha256::sha256;
use std::cell::RefCell;
use std::rc::Rc;
use std::vec::Vec;

struct Patient {
    each: u32,
    left: u32,
}

impl Wait for Patient {
    fn begin(&mut self) {
        self.left = self.each;
    }

    fn wait(&mut self) -> bool {
        self.left = self.left.saturating_sub(1);
        self.left > 0
    }
}

fn patient() -> Patient {
    Patient { each: 50, left: 50 }
}

type Rig = (Tpm2<Tis<Handle>>, Rc<RefCell<Model>>);

fn rig(model: Model) -> Rig {
    let shared = Rc::new(RefCell::new(model));
    (Tpm2::new(Tis::new(Handle(shared.clone()))), shared)
}

/// A TPM found and started.
fn started(model: Model) -> Rig {
    let (mut tpm, shared) = rig(model);
    tpm.transport().start(&mut patient()).unwrap();
    assert_eq!(tpm.startup(false, &mut patient()), Ok(true));
    (tpm, shared)
}

fn hash2(one: &[u8], two: &[u8]) -> [u8; 32] {
    sha256(&[one, two])
}

#[test]
fn pcr_extends_command_is_the_specifications_bytes() {
    let digest: [u8; 32] = core::array::from_fn(|index| index as u8);
    let (command, length) = pcr_extend_command(10, &digest);
    let mut expected: Vec<u8> = [
        0x80, 0x02, // TPM_ST_SESSIONS
        0, 0, 0, 65, // its length
        0, 0, 0x01, 0x82, // TPM_CC_PCR_Extend
        0, 0, 0, 10, // the PCR's handle
        0, 0, 0, 9, // the authorization area's size
        0x40, 0, 0, 0x09, // TPM_RS_PW
        0, 0, // no nonce
        0, // no attributes
        0, 0, // an empty password
        0, 0, 0, 1, // one digest
        0, 0x0b, // TPM_ALG_SHA256
    ]
    .to_vec();
    expected.extend(digest);
    assert_eq!(command[..length], expected[..]);
}

#[test]
fn the_interface_is_found_its_interrupts_turned_off_and_locality_0_taken() {
    let (mut tpm, shared) = rig(Model::new());
    let identity = tpm.transport().start(&mut patient()).unwrap();
    assert_eq!(
        (identity.vendor, identity.device, identity.revision),
        (0x1014, 0x0001, 0x4e)
    );
    assert_eq!(tpm.transport().identity(), Some(identity));
    assert!(shared.borrow().active);
    assert_eq!(shared.borrow().int_enable, 0);
}

#[test]
fn nothing_there_or_not_a_tpm_2_is_no_device() {
    // A bus with nothing on it reads as ones or as zeros, and one look's enough to know: nothing's waited for,
    // which with zeros it would be, ACCESS never being valid.
    for floats in [0xff, 0] {
        let mut model = Model::new();
        model.absent = Some(floats);
        let (mut tpm, shared) = rig(model);
        assert_eq!(tpm.transport().start(&mut patient()), Err(TpmError::NoDevice));
        assert_eq!(shared.borrow().looks_at_nothing, 1, "{floats:#x}");
        // Nor is anything sent to it after.
        assert_eq!(tpm.startup(false, &mut patient()), Err(TpmError::NoDevice));
        assert_eq!(shared.borrow().looks_at_nothing, 1, "{floats:#x}");
    }
    // The TIS 1.3 interface a TPM 1.2 has.
    let mut model = Model::new();
    model.interface_version = 2;
    let (mut tpm, shared) = rig(model);
    assert_eq!(tpm.transport().start(&mut patient()), Err(TpmError::NoDevice));
    assert_eq!(tpm.startup(false, &mut patient()), Err(TpmError::NoDevice));
    assert!(!shared.borrow().active && shared.borrow().commands.is_empty());
    // One whose ACCESS never becomes valid.
    let mut model = Model::new();
    model.valid_after = u32::MAX;
    let (mut tpm, _) = rig(model);
    assert_eq!(tpm.transport().start(&mut patient()), Err(TpmError::NoDevice));
}

#[test]
fn a_locality_never_given_is_given_up_on_and_a_slow_one_waited_for() {
    let mut model = Model::new();
    model.never_grants = true;
    let (mut tpm, _) = rig(model);
    assert_eq!(tpm.transport().start(&mut patient()), Err(TpmError::Timeout));
    assert_eq!(tpm.transport().identity(), None);
    let mut model = Model::new();
    model.grant_after = 30;
    model.valid_after = 30;
    started(model);
}

#[test]
fn startup_starts_it_once_and_finding_it_started_is_no_failure() {
    let (mut tpm, shared) = rig(Model::new());
    let mut wait = patient();
    tpm.transport().start(&mut wait).unwrap();
    // Nothing works before it.
    assert_eq!(tpm.pcr_read(0, &mut wait), Err(TpmError::Code(RC_INITIALIZE)));
    assert_eq!(tpm.startup(false, &mut wait), Ok(true));
    assert_eq!(tpm.startup(false, &mut wait), Ok(false));
    assert_eq!(
        shared.borrow().commands[1],
        [0x80, 0x01, 0, 0, 0, 12, 0, 0, 0x01, 0x44, 0, 0]
    );
    assert_eq!(shared.borrow().state, State::Idle);
}

#[test]
fn a_pcr_is_extended_as_the_hash_of_what_it_was_and_the_digest() {
    let (mut tpm, shared) = started(Model::new());
    let mut wait = patient();
    assert_eq!(tpm.pcr_read(10, &mut wait), Ok([0; 32]));
    let first = sha256(&[b"the first thing measured"]);
    let second = sha256(&[b"the second"]);
    tpm.pcr_extend(10, &first, &mut wait).unwrap();
    let after_one = sha256(&[&[0; 32], &first]);
    assert_eq!(tpm.pcr_read(10, &mut wait), Ok(after_one));
    tpm.pcr_extend(10, &second, &mut wait).unwrap();
    let after_two = sha256(&[&after_one, &second]);
    assert_eq!(tpm.pcr_read(10, &mut wait), Ok(after_two));
    assert_eq!(extended([0; 32], &[first, second], hash2), after_two);
    assert_eq!(extended(after_one, &[second], hash2), after_two);
    assert_eq!(extended(after_one, &[], hash2), after_one);
    // Order matters, and no other PCR moved.
    assert_ne!(extended([0; 32], &[second, first], hash2), after_two);
    for pcr in (0..24).filter(|pcr| *pcr != 10) {
        assert_eq!(tpm.pcr_read(pcr, &mut wait), Ok([0; 32]), "PCR {pcr}");
    }
    assert_eq!(shared.borrow().pcrs[10], after_two);
}

#[test]
fn each_pcr_is_selected_by_its_own_bit() {
    let (mut tpm, shared) = started(Model::new());
    let mut wait = patient();
    for pcr in 0..24 {
        let digest = [pcr as u8 + 1; 32];
        tpm.pcr_extend(pcr, &digest, &mut wait).unwrap();
        assert_eq!(
            tpm.pcr_read(pcr, &mut wait),
            Ok(sha256(&[&[0; 32], &digest])),
            "PCR {pcr}"
        );
    }
    let before = shared.borrow().commands.len();
    for pcr in [24, 32, u32::MAX] {
        assert_eq!(tpm.pcr_read(pcr, &mut wait), Err(TpmError::NoSuchPcr));
        assert_eq!(tpm.pcr_extend(pcr, &[0; 32], &mut wait), Err(TpmError::NoSuchPcr));
    }
    assert_eq!(shared.borrow().commands.len(), before);
}

#[test]
fn shutdown_saves_what_a_startup_of_saved_state_brings_back() {
    let (mut tpm, shared) = started(Model::new());
    let mut wait = patient();
    let digest = sha256(&[b"kept"]);
    tpm.pcr_extend(7, &digest, &mut wait).unwrap();
    let value = tpm.pcr_read(7, &mut wait).unwrap();
    tpm.shutdown(true, &mut wait).unwrap();
    // Power off and on: the PCRs are gone but for what was saved.
    shared.borrow_mut().started = false;
    shared.borrow_mut().pcrs = [[0xff; 32]; 24];
    assert_eq!(tpm.startup(true, &mut wait), Ok(true));
    assert_eq!(tpm.pcr_read(7, &mut wait), Ok(value));
    // And with nothing saved, a startup of saved state is refused, by the TPM's own code.
    tpm.shutdown(false, &mut wait).unwrap();
    shared.borrow_mut().started = false;
    assert_eq!(tpm.startup(true, &mut wait), Err(TpmError::Code(0x084)));
    assert_eq!(tpm.startup(false, &mut wait), Ok(true));
    assert_eq!(tpm.pcr_read(7, &mut wait), Ok([0; 32]));
}

#[test]
fn random_bytes_come_however_few_at_a_time_the_tpm_gives_them() {
    for limit in [32, 5, 1] {
        let mut model = Model::new();
        model.random_limit = limit;
        let (mut tpm, shared) = started(model);
        let mut bytes = [0; 100];
        tpm.get_random(&mut bytes, &mut patient()).unwrap();
        // The model's generator, in order, with nothing dropped or doubled.
        let mut expected = 1u8;
        for byte in bytes {
            assert_eq!(byte, expected);
            expected = expected.wrapping_mul(31).wrapping_add(7);
        }
        // Never asked for more than a digest's worth, nor for more than is still wanted.
        let asked: Vec<u16> = shared.borrow().commands[1..]
            .iter()
            .map(|command| u16::from_be_bytes([command[10], command[11]]))
            .collect();
        assert!(asked.iter().all(|asked| *asked <= 32));
        if limit == 32 {
            assert_eq!(asked, [32, 32, 32, 4]);
        }
    }
    let (mut tpm, shared) = started(Model::new());
    tpm.get_random(&mut [], &mut patient()).unwrap();
    assert_eq!(shared.borrow().commands.len(), 1);
}

#[test]
fn a_tpm_that_gives_no_random_bytes_or_too_many_is_a_failure_not_a_hang() {
    let mut model = Model::new();
    model.random_limit = 0;
    let (mut tpm, shared) = started(model);
    let mut bytes = [0; 8];
    assert_eq!(tpm.get_random(&mut bytes, &mut patient()), Err(TpmError::Malformed));
    assert_eq!(shared.borrow().commands.len(), 5);
    let mut model = Model::new();
    model.random_overflows = true;
    let (mut tpm, _) = started(model);
    assert_eq!(tpm.get_random(&mut bytes, &mut patient()), Err(TpmError::Malformed));
    assert_eq!(bytes, [0; 8]);
}

#[test]
fn the_manufacturer_is_its_four_characters() {
    let (mut tpm, _) = started(Model::new());
    assert_eq!(tpm.manufacturer(&mut patient()), Ok(*b"MODL"));
}

#[test]
fn any_burst_count_carries_a_command_and_its_response() {
    for burst in [1, 2, 3, 9, 10, 11, 64, 4096] {
        let mut model = Model::new();
        model.burst = burst;
        let (mut tpm, _) = started(model);
        let mut wait = patient();
        let digest = [burst as u8; 32];
        tpm.pcr_extend(3, &digest, &mut wait).unwrap();
        assert_eq!(
            tpm.pcr_read(3, &mut wait),
            Ok(sha256(&[&[0; 32], &digest])),
            "burst {burst}"
        );
    }
}

#[test]
fn a_slow_tpm_is_waited_for_at_each_step() {
    let mut model = Model::new();
    model.execution_looks = 40;
    model.ready_after = 40;
    let (mut tpm, _) = started(model);
    let mut wait = patient();
    tpm.pcr_extend(3, &[1; 32], &mut wait).unwrap();
    assert_eq!(tpm.pcr_read(3, &mut wait), Ok(sha256(&[&[0; 32], &[1; 32]])));
}

#[test]
fn a_command_that_never_finishes_is_cancelled_and_the_next_one_works() {
    let (mut tpm, shared) = started(Model::new());
    let mut wait = patient();
    shared.borrow_mut().never_finishes = true;
    assert_eq!(tpm.pcr_read(0, &mut wait), Err(TpmError::Timeout));
    assert_eq!(shared.borrow().cancelled, 1);
    assert_eq!(tpm.transport().aborted(), 1);
    shared.borrow_mut().never_finishes = false;
    assert_eq!(tpm.pcr_read(0, &mut wait), Ok([0; 32]));
    assert_eq!(tpm.transport().aborted(), 1);
}

#[test]
fn a_tpm_that_disagrees_about_a_commands_length_is_caught_before_its_run() {
    let (mut tpm, shared) = started(Model::new());
    let mut wait = patient();
    let run = shared.borrow().commands.len();
    shared.borrow_mut().expects_more = true;
    assert_eq!(tpm.pcr_extend(0, &[1; 32], &mut wait), Err(TpmError::Interface));
    shared.borrow_mut().expects_less = true;
    assert_eq!(tpm.pcr_extend(0, &[1; 32], &mut wait), Err(TpmError::Interface));
    // Neither ran, and the interface is back where a command can start.
    assert_eq!(shared.borrow().commands.len(), run);
    assert_eq!(shared.borrow().state, State::Idle);
    assert_eq!(tpm.pcr_read(0, &mut wait), Ok([0; 32]));
    assert_eq!(tpm.transport().aborted(), 2);
}

#[test]
fn a_response_longer_or_shorter_than_it_says_is_refused() {
    let (mut tpm, shared) = started(Model::new());
    let mut wait = patient();
    shared.borrow_mut().response_longer_than_said = true;
    assert_eq!(tpm.pcr_read(0, &mut wait), Err(TpmError::Interface));
    shared.borrow_mut().response_shorter_than_said = true;
    assert_eq!(tpm.pcr_read(0, &mut wait), Err(TpmError::Interface));
    // A length less than a header's, and one more than there's room for.
    shared.borrow_mut().claim_length = Some(9);
    assert_eq!(tpm.pcr_read(0, &mut wait), Err(TpmError::Malformed));
    shared.borrow_mut().claim_length = Some(97);
    assert_eq!(tpm.pcr_read(0, &mut wait), Err(TpmError::TooLong));
    shared.borrow_mut().claim_length = Some(u32::MAX);
    assert_eq!(tpm.pcr_read(0, &mut wait), Err(TpmError::TooLong));
    // One byte less than it has, which leaves a byte in the FIFO.
    shared.borrow_mut().claim_length = Some(61);
    assert_eq!(tpm.pcr_read(0, &mut wait), Err(TpmError::Interface));
    assert_eq!(tpm.pcr_read(0, &mut wait), Ok([0; 32]));
    assert_eq!(shared.borrow().state, State::Idle);
}

#[test]
fn a_response_that_isnt_the_commands_is_malformed() {
    let (mut tpm, shared) = started(Model::new());
    let mut wait = patient();
    tpm.pcr_extend(5, &[9; 32], &mut wait).unwrap();
    // PCR_Read's: the tag, the selection it says it read, how many digests, and a digest's size.
    shared.borrow_mut().wrong_tag = true;
    assert_eq!(tpm.pcr_read(5, &mut wait), Err(TpmError::Malformed));
    for at in [14, 17, 19, 21, 22, 23, 27, 28, 29] {
        shared.borrow_mut().corrupt = Some((at, 1));
        assert_eq!(tpm.pcr_read(5, &mut wait), Err(TpmError::Malformed), "byte {at}");
    }
    // PCR_Extend's: its parameter size and the session's answer.
    shared.borrow_mut().wrong_tag = true;
    assert_eq!(tpm.pcr_extend(5, &[9; 32], &mut wait), Err(TpmError::Malformed));
    for at in [13, 15, 18] {
        shared.borrow_mut().corrupt = Some((at, 1));
        assert_eq!(
            tpm.pcr_extend(5, &[9; 32], &mut wait),
            Err(TpmError::Malformed),
            "byte {at}"
        );
    }
    // GetRandom's: more bytes than it gave, and fewer.
    let mut bytes = [0; 16];
    shared.borrow_mut().corrupt = Some((11, 1));
    assert_eq!(tpm.get_random(&mut bytes, &mut wait), Err(TpmError::Malformed));
    shared.borrow_mut().corrupt = Some((11, 0x18));
    assert_eq!(tpm.get_random(&mut bytes, &mut wait), Err(TpmError::Malformed));
    // GetCapability's: another capability, another property, two of them.
    for at in [14, 18, 22] {
        shared.borrow_mut().corrupt = Some((at, 2));
        assert_eq!(tpm.manufacturer(&mut wait), Err(TpmError::Malformed), "byte {at}");
    }
    // A failure with more to it than a header.
    shared.borrow_mut().corrupt = Some((9, 1));
    assert_eq!(tpm.pcr_read(5, &mut wait), Err(TpmError::Malformed));
    // And the TPM's own refusals come back as its codes.
    let unknown = [0x80, 0x01, 0, 0, 0, 10, 0, 0, 0x7f, 0xff];
    let mut response = [0; 32];
    assert_eq!(tpm.transport().transact(&unknown, &mut response, &mut wait), Ok(10));
    assert_eq!(response[..10], [0x80, 0x01, 0, 0, 0, 10, 0, 0, 0x01, 0x43]);
}

/// A transport that answers with what it's told to, and says it's as long as it's told to.
struct Canned(Vec<u8>, usize);

impl Transport for Canned {
    fn transact(&mut self, _command: &[u8], response: &mut [u8], _wait: &mut dyn Wait) -> Result<usize, TpmError> {
        response[..self.0.len()].copy_from_slice(&self.0);
        Ok(self.1)
    }
}

#[test]
fn a_header_whose_length_isnt_what_the_transport_carried_is_malformed() {
    // PCR_Read's response for PCR 3, as the specification has it.
    let mut good = [0x80, 0x01, 0, 0, 0, 62, 0, 0, 0, 0, 0, 0, 0, 1].to_vec();
    good.extend([0, 0, 0, 1, 0, 0x0b, 3, 0b1000, 0, 0]);
    good.extend([0, 0, 0, 1, 0, 32]);
    good.extend([7; 32]);
    let mut tpm = Tpm2::new(Canned(good.clone(), 62));
    assert_eq!(tpm.pcr_read(3, &mut patient()), Ok([7; 32]));
    // The same bytes with a header that says one fewer, or one more: every field after it is in its place,
    // and it's still not a response to believe.
    for claimed in [61, 63, 10, 0] {
        let mut lying = good.clone();
        lying[5] = claimed;
        let mut tpm = Tpm2::new(Canned(lying, 62));
        assert_eq!(
            tpm.pcr_read(3, &mut patient()),
            Err(TpmError::Malformed),
            "claiming {claimed}"
        );
    }
    // And a transport that says it carried more than there's room for.
    let mut tpm = Tpm2::new(Canned(good, 97));
    assert_eq!(tpm.pcr_read(3, &mut patient()), Err(TpmError::Malformed));
}

#[test]
fn a_locality_given_up_is_taken_again_for_the_next_command() {
    let (mut tpm, shared) = started(Model::new());
    let mut wait = patient();
    tpm.transport().release();
    assert!(!shared.borrow().active);
    assert_eq!(shared.borrow().releases, 1);
    assert_eq!(tpm.pcr_read(0, &mut wait), Ok([0; 32]));
    assert!(shared.borrow().active);
}

#[test]
fn a_response_with_no_room_for_its_header_isnt_started() {
    let (mut tpm, shared) = started(Model::new());
    let before = shared.borrow().commands.len();
    let command = [0x80, 0x01, 0, 0, 0, 12, 0, 0, 0x01, 0x7b, 0, 4];
    assert_eq!(
        tpm.transport().transact(&command, &mut [0; 9], &mut patient()),
        Err(TpmError::TooLong)
    );
    assert_eq!(
        tpm.transport().transact(&[], &mut [0; 32], &mut patient()),
        Err(TpmError::Malformed)
    );
    assert_eq!(shared.borrow().commands.len(), before);
    // Room for the header and not the rest: it ran, and its response is dropped.
    assert_eq!(
        tpm.transport().transact(&command, &mut [0; 12], &mut patient()),
        Err(TpmError::TooLong)
    );
    assert_eq!(shared.borrow().state, State::Idle);
}
