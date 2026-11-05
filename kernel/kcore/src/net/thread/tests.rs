use super::mle::{self, MleError};
use super::*;
use std::vec::Vec;

/// The kernel's crypto, which is RustCrypto's HMAC and AES under `hermes_crypto`.
struct Soft;

impl Crypto for Soft {
    fn hmac_sha256(&self, key: &[u8], data: &[u8]) -> [u8; 32] {
        hermes_crypto::hmac::hmac_sha256(key, data)
    }

    fn ccm_seal(&self, key: &[u8; 16], nonce: &[u8; 13], aad: &[u8], data: &mut [u8], tag: &mut [u8; 4]) {
        hermes_crypto::ccm::Aes128Ccm::new(key).seal(nonce, aad, data, tag);
    }

    fn ccm_open(&self, key: &[u8; 16], nonce: &[u8; 13], aad: &[u8], data: &mut [u8], tag: &[u8; 4]) -> bool {
        hermes_crypto::ccm::Aes128Ccm::new(key)
            .open(nonce, aad, data, tag)
            .is_ok()
    }
}

fn hex(text: &str) -> Vec<u8> {
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap())
        .collect()
}

const NETWORK_KEY: [u8; 16] = [
    0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff,
];

fn dataset() -> Dataset {
    Dataset {
        network_key: NETWORK_KEY,
        pan_id: 0xface,
        channel: 26,
        mesh_local_prefix: [0xfd, 0xde, 0xad, 0x00, 0xbe, 0xef, 0x00, 0x00],
        key_sequence: 0,
    }
}

#[test]
fn keys_are_hmac_sha256_of_the_sequence_and_thread() {
    // Python's hmac and hashlib, and the keys Wireshark's Thread documentation gives for this network key.
    let k = keys(&Soft, &NETWORK_KEY, 0);
    assert_eq!(k.mle[..], hex("5445f4158fd75912175809f8b57a66a4")[..]);
    assert_eq!(k.mac[..], hex("de89c53af382b421e0fde5a9bae3bef0")[..]);
    assert_eq!(
        keys(&Soft, &NETWORK_KEY, 7).mle[..],
        hex("4f83e869547dfa64f2bb29ca288f9aa1")[..]
    );
}

// A Parent Request that Python secured from Thread's description, with pyca/cryptography's AESCCM:
// from fe80::f6ce:3600:0:1 to ff02::2, frame counter 5, key sequence 0.
const PYTHON_PARENT_REQUEST: &str = "0015050000000000000001abaca928ed500d7588f3428f81a4a13ae977254a2a2f1cc290";

fn ip(text: &str) -> Ipv6Addr {
    text.parse().unwrap()
}

#[test]
fn opens_what_python_secured() {
    let mut payload = hex(PYTHON_PARENT_REQUEST);
    let key = keys(&Soft, &NETWORK_KEY, 0).mle;
    let (secured, plain) = mle::open(
        &Soft,
        &key,
        0,
        None,
        ip("fe80::f6ce:3600:0:1"),
        ALL_ROUTERS,
        &mut payload,
    )
    .unwrap();
    assert_eq!(secured.counter, 5);
    let message = mle::Message::parse(plain).unwrap();
    assert_eq!(message.command, mle::command::PARENT_REQUEST);
    assert_eq!(message.get(mle::tlv::MODE), Some(&[0x09][..]));
    assert_eq!(message.get(mle::tlv::CHALLENGE), Some(&[0, 1, 2, 3, 4, 5, 6, 7][..]));
    assert_eq!(message.get(mle::tlv::SCAN_MASK), Some(&[0x80][..]));
    assert_eq!(message.get_u16(mle::tlv::VERSION), Some(2));

    // And this end seals the same message the same way.
    let mut out = [0; 64];
    out[mle::SECURE_HEADER..mle::SECURE_HEADER + plain.len()].copy_from_slice(plain);
    let plain_len = plain.len();
    let length = mle::seal(
        &Soft,
        &key,
        0,
        5,
        ip("fe80::f6ce:3600:0:1"),
        ALL_ROUTERS,
        &mut out,
        plain_len,
    )
    .unwrap();
    assert_eq!(out[..length], hex(PYTHON_PARENT_REQUEST)[..]);
}

#[test]
fn a_message_changed_replayed_or_under_another_key_is_refused() {
    let key = keys(&Soft, &NETWORK_KEY, 0).mle;
    let src = ip("fe80::f6ce:3600:0:1");
    let good = hex(PYTHON_PARENT_REQUEST);
    // Any byte of it.
    for at in 1..good.len() {
        let mut bad = good.clone();
        bad[at] ^= 0x01;
        let result = mle::open(&Soft, &key, 0, None, src, ALL_ROUTERS, &mut bad);
        assert!(result.is_err(), "byte {at}");
    }
    // From another sender, or to another destination: the nonce and the additional data.
    let mut bad = good.clone();
    assert_eq!(
        mle::open(&Soft, &key, 0, None, ip("fe80::f6ce:3600:0:2"), ALL_ROUTERS, &mut bad).map(|_| ()),
        Err(MleError::Unauthentic)
    );
    let mut bad = good.clone();
    assert_eq!(
        mle::open(&Soft, &key, 0, None, src, ip("ff02::1"), &mut bad).map(|_| ()),
        Err(MleError::Unauthentic)
    );
    // A counter no higher than the last heard is a replay.
    let mut again = good.clone();
    assert_eq!(
        mle::open(&Soft, &key, 0, Some(5), src, ALL_ROUTERS, &mut again).map(|_| ()),
        Err(MleError::Replayed)
    );
    let mut again = good.clone();
    assert!(mle::open(&Soft, &key, 0, Some(4), src, ALL_ROUTERS, &mut again).is_ok());
    // Another network's key, another key sequence, and no security at all.
    let other = keys(&Soft, &[0x55; 16], 0).mle;
    let mut bad = good.clone();
    assert_eq!(
        mle::open(&Soft, &other, 0, None, src, ALL_ROUTERS, &mut bad).map(|_| ()),
        Err(MleError::Unauthentic)
    );
    let mut bad = good.clone();
    assert_eq!(
        mle::open(&Soft, &key, 1, None, src, ALL_ROUTERS, &mut bad).map(|_| ()),
        Err(MleError::WrongKey)
    );
    let mut bad = good.clone();
    bad[0] = 255;
    assert_eq!(
        mle::open(&Soft, &key, 0, None, src, ALL_ROUTERS, &mut bad).map(|_| ()),
        Err(MleError::Insecure)
    );
}

/// A message on its way: from, to, and the UDP payload.
type Sent = (Ipv6Addr, Ipv6Addr, Vec<u8>);

fn rng(seed: u32) -> impl FnMut() -> u32 {
    let mut state = seed;
    move || {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        state
    }
}

const LEADER_EXT: [u8; 8] = [0xf4, 0xce, 0x36, 0, 0, 0, 0, 1];
const CHILD_EXT: [u8; 8] = [0xf4, 0xce, 0x36, 0, 0, 0, 0, 2];

fn exchange(from: &mut Node<4>, to: &mut Node<4>, message: Sent, r: &mut impl FnMut() -> u32) -> (Event, Vec<Sent>) {
    let mut out = Vec::new();
    let src = from.link_local();
    let (_, dst, mut payload) = message;
    let me = to.link_local();
    let event = to.input(&Soft, src, dst, &mut payload, r, &mut |d, p| {
        out.push((me, d, p.to_vec()))
    });
    (event, out)
}

#[test]
fn a_child_attaches_to_its_leader() {
    let mut r = rng(1);
    let mut leader = Node::<4>::new(&Soft, dataset(), LEADER_EXT);
    let mut child = Node::<4>::new(&Soft, dataset(), CHILD_EXT);
    leader.start_leader(&mut r);
    assert_eq!(leader.role(), Role::Leader);
    assert_eq!(leader.rloc16() & 0x1ff, 0);
    child.start_child(0);
    let mut sent = Vec::new();
    let ll = child.link_local();
    child.poll(&Soft, 0, &mut r, &mut |d, p| sent.push((ll, d, p.to_vec())));
    let request = sent.pop().unwrap();
    assert_eq!(request.1, ALL_ROUTERS);

    let (event, mut answers) = exchange(&mut child, &mut leader, request.clone(), &mut r);
    assert_eq!(event, Event::None);
    let response = answers.pop().unwrap();
    assert_eq!(response.1, child.link_local());
    // The same Parent Request again is a replay, and isn't answered.
    let (event, again) = exchange(&mut child, &mut leader, request, &mut r);
    assert_eq!(event, Event::Refused(MleError::Replayed));
    assert!(again.is_empty());

    let (event, mut answers) = exchange(&mut leader, &mut child, response.clone(), &mut r);
    assert_eq!(event, Event::None);
    let child_id_request = answers.pop().unwrap();
    assert_eq!(child_id_request.1, leader.link_local());
    let (event, mut answers) = exchange(&mut child, &mut leader, child_id_request, &mut r);
    let given = leader.rloc16() | 1;
    assert_eq!(
        event,
        Event::ChildAdded {
            rloc16: given,
            ext: CHILD_EXT
        }
    );
    let child_id_response = answers.pop().unwrap();
    let (event, _) = exchange(&mut leader, &mut child, child_id_response.clone(), &mut r);
    assert_eq!(
        event,
        Event::Attached {
            rloc16: given,
            parent: leader.rloc16()
        }
    );
    assert_eq!(child.role(), Role::Child);
    assert_eq!(child.rloc(), address(dataset().mesh_local_prefix, rloc_iid(given)));
    assert_eq!(leader.children().collect::<Vec<_>>(), [given]);
    // Once attached, the parent's messages are still held to its counter.
    let (event, _) = exchange(&mut leader, &mut child, child_id_response, &mut r);
    assert_eq!(event, Event::Refused(MleError::Replayed));
}

#[test]
fn a_response_that_doesnt_answer_the_challenge_is_refused() {
    let mut r = rng(2);
    let mut leader = Node::<4>::new(&Soft, dataset(), LEADER_EXT);
    let mut child = Node::<4>::new(&Soft, dataset(), CHILD_EXT);
    leader.start_leader(&mut r);
    child.start_child(0);
    let mut sent = Vec::new();
    let ll = child.link_local();
    child.poll(&Soft, 0, &mut r, &mut |d, p| sent.push((ll, d, p.to_vec())));
    let first = sent.pop().unwrap();
    let (_, mut answers) = exchange(&mut child, &mut leader, first, &mut r);
    let old_response = answers.pop().unwrap();
    // The child asks again with a new challenge, so the leader's answer to the first is stale.
    child.poll(&Soft, RETRY_MS, &mut r, &mut |d, p| sent.push((ll, d, p.to_vec())));
    assert_eq!(child.parent_requests, 2);
    let (event, answers) = exchange(&mut leader, &mut child, old_response, &mut r);
    assert_eq!(event, Event::Refused(MleError::Unauthentic));
    assert!(answers.is_empty());
    assert_eq!(child.role(), Role::Detached);

    // A Child ID Request with the wrong response gets no address from the leader.
    let second = sent.pop().unwrap();
    let (_, mut answers) = exchange(&mut child, &mut leader, second, &mut r);
    let response = answers.pop().unwrap();
    let (_, mut answers) = exchange(&mut leader, &mut child, response, &mut r);
    let (from, to, payload) = answers.pop().unwrap();
    let key = child.keys().mle;
    let mut plain_buffer = payload.clone();
    let (secured, plain) = mle::open(&Soft, &key, 0, None, from, to, &mut plain_buffer).unwrap();
    let mut forged = plain.to_vec();
    // The Response TLV is the first, after the command: change its last byte.
    forged[2 + 7] ^= 0xff;
    let mut out = [0; 160];
    out[mle::SECURE_HEADER..mle::SECURE_HEADER + forged.len()].copy_from_slice(&forged);
    let length = mle::seal(&Soft, &key, 0, secured.counter + 1, from, to, &mut out, forged.len()).unwrap();
    let (event, answers) = exchange(&mut child, &mut leader, (from, to, out[..length].to_vec()), &mut r);
    assert_eq!(event, Event::Refused(MleError::Unauthentic));
    assert!(answers.is_empty());
    assert_eq!(leader.children().count(), 0);
}

#[test]
fn a_node_with_another_network_key_never_attaches() {
    let mut r = rng(3);
    let mut leader = Node::<4>::new(&Soft, dataset(), LEADER_EXT);
    let other = Dataset {
        network_key: [0x42; 16],
        ..dataset()
    };
    let mut child = Node::<4>::new(&Soft, other, CHILD_EXT);
    leader.start_leader(&mut r);
    child.start_child(0);
    let mut sent = Vec::new();
    let ll = child.link_local();
    child.poll(&Soft, 0, &mut r, &mut |d, p| sent.push((ll, d, p.to_vec())));
    let (event, answers) = exchange(&mut child, &mut leader, sent.pop().unwrap(), &mut r);
    assert_eq!(event, Event::Refused(MleError::Unauthentic));
    assert!(answers.is_empty());
}
