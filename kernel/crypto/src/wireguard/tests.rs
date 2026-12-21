//! Both ends of this module against each other, in memory, for what Linux's WireGuard would never send; the kernel's
//! test has Linux's as the other end.

use super::*;

const SOURCE: &[u8] = &[10, 0, 2, 15, 0xca, 0x6c];

fn pair() -> (Tunnel, Tunnel) {
    let a = [0x11; 32];
    let b = [0x22; 32];
    let public = |private: [u8; 32]| SecretKey::from_bytes(private).public_key();
    let psk = [0x33; 32];
    let initiator = Tunnel::new(&Config {
        private_key: a,
        peer_public_key: public(b),
        preshared_key: psk,
    })
    .unwrap();
    let responder = Tunnel::new(&Config {
        private_key: b,
        peer_public_key: public(a),
        preshared_key: psk,
    })
    .unwrap();
    (initiator, responder)
}

fn random(seed: u8) -> [u8; 60] {
    core::array::from_fn(|i| seed.wrapping_mul(17).wrapping_add(i as u8))
}

fn timestamp(seconds: u64) -> [u8; 12] {
    let mut out = [0; 12];
    out[..8].copy_from_slice(&(0x4000_0000_0000_000a + seconds).to_be_bytes());
    out
}

/// A whole handshake, at `now`: the initiation, the response, and the initiator's keepalive confirming it.
fn handshake(initiator: &mut Tunnel, responder: &mut Tunnel, now: u64, seed: u8) {
    let mut initiation = [0; INITIATION_LEN];
    initiator.initiate(
        now,
        timestamp(now / 1000 + u64::from(seed)),
        random(seed)[..36].try_into().unwrap(),
        &mut initiation,
    );
    let mut reply = [0; INITIATION_LEN];
    let length = match responder.receive(now, SOURCE, &mut initiation, random(seed + 1), &mut reply) {
        Ok(Received::Reply(length)) => length,
        other => panic!("{other:?}"),
    };
    let mut ignored = [0; INITIATION_LEN];
    assert_eq!(
        initiator.receive(now, SOURCE, &mut reply[..length], random(seed + 2), &mut ignored),
        Ok(Received::Nothing)
    );
    assert!(initiator.has_session());
    // The responder only uses its session once the initiator has.
    assert!(!responder.has_session() || seed > 1);
    let mut keepalive = [0; 64];
    let length = initiator.encrypt(now, &[], &mut keepalive).unwrap();
    assert_eq!(length, DATA_OVERHEAD);
    assert_eq!(
        responder.receive(now, SOURCE, &mut keepalive[..length], random(seed + 3), &mut ignored),
        Ok(Received::Packet(&[]))
    );
    assert!(responder.has_session());
}

#[test]
fn hchacha20_as_the_xchacha_draft_has_it() {
    // draft-irtf-cfrg-xchacha-03 §2.2.1.
    let key: [u8; 32] = core::array::from_fn(|i| i as u8);
    let input = [0, 0, 0, 0x09, 0, 0, 0, 0x4a, 0, 0, 0, 0, 0x31, 0x41, 0x59, 0x27];
    let hex = "82413b4227b27bfed30e42508a877d73a0f9e4d58a74a853c12ec41326d3ecdc";
    let wanted: [u8; 32] = core::array::from_fn(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap());
    assert_eq!(hchacha20(&key, &input), wanted);
}

#[test]
fn a_handshake_and_data_both_ways() {
    let (mut initiator, mut responder) = pair();
    handshake(&mut initiator, &mut responder, 1000, 1);
    let mut ignored = [0; INITIATION_LEN];
    for (from, to, text) in [(0, 1, &b"ping from the initiator"[..]), (1, 0, b"pong")] {
        let mut message = [0; 128];
        let (sender, receiver) = if from == 0 {
            (&mut initiator, &mut responder)
        } else {
            (&mut responder, &mut initiator)
        };
        let length = sender.encrypt(2000, text, &mut message).unwrap();
        assert_eq!(length % 16, 0);
        let _ = to;
        match receiver.receive(2000, SOURCE, &mut message[..length], random(9), &mut ignored) {
            Ok(Received::Packet(packet)) => assert_eq!(&packet[..text.len()], text),
            other => panic!("{other:?}"),
        }
    }
}

#[test]
fn replayed_and_old_counters_are_dropped() {
    let (mut initiator, mut responder) = pair();
    handshake(&mut initiator, &mut responder, 1000, 1);
    let mut ignored = [0; INITIATION_LEN];
    let mut messages = std::vec::Vec::new();
    for _ in 0..WINDOW + 10 {
        let mut message = [0; 48];
        initiator.encrypt(1000, b"x", &mut message).unwrap();
        messages.push(message);
    }
    // Out of order is fine, once each.
    let mut take = |index: usize, responder: &mut Tunnel| {
        let mut message = messages[index];
        responder
            .receive(1000, SOURCE, &mut message, random(5), &mut ignored)
            .map(|_| ())
    };
    assert_eq!(take(5, &mut responder), Ok(()));
    assert_eq!(take(3, &mut responder), Ok(()));
    assert_eq!(take(5, &mut responder), Err(WgError::Replay));
    assert_eq!(take(3, &mut responder), Err(WgError::Replay));
    // The keepalive of the handshake was 0, and the data started at 1: the newest, then one the window's passed.
    let newest = (WINDOW + 9) as usize;
    assert_eq!(take(newest, &mut responder), Ok(()));
    assert_eq!(take(4, &mut responder), Err(WgError::Replay));
    assert_eq!(take(newest - WINDOW as usize + 1, &mut responder), Ok(()));
    // Forged: a bit flipped, which neither decrypts nor moves the window.
    let mut forged = messages[100];
    forged[20] ^= 1;
    let mut other = [0; INITIATION_LEN];
    assert_eq!(
        responder.receive(1000, SOURCE, &mut forged, random(5), &mut other),
        Err(WgError::Unauthentic)
    );
    assert_eq!(take(100 + WINDOW as usize / 2, &mut responder), Ok(()));
}

#[test]
fn the_replay_window_alone() {
    let mut replay = Replay::new();
    assert!(replay.allows(0));
    replay.take(0);
    assert!(!replay.allows(0));
    replay.take(WINDOW + 5);
    assert!(!replay.allows(5));
    assert!(replay.allows(6));
    assert!(!replay.allows(REJECT_AFTER_MESSAGES));
    // A jump of more than the window forgets all before it.
    replay.take(10 * WINDOW);
    assert!(replay.allows(9 * WINDOW + 1));
    assert!(!replay.allows(9 * WINDOW));
}

#[test]
fn mac1_is_checked_first_and_an_old_initiation_is_a_replay() {
    let (mut initiator, mut responder) = pair();
    let mut initiation = [0; INITIATION_LEN];
    initiator.initiate(0, timestamp(5), random(1)[..36].try_into().unwrap(), &mut initiation);
    let mut reply = [0; INITIATION_LEN];
    let mut bad = initiation;
    bad[50] ^= 1;
    assert_eq!(
        responder.receive(0, SOURCE, &mut bad, random(2), &mut reply),
        Err(WgError::BadMac1)
    );
    let mut copy = initiation;
    assert!(matches!(
        responder.receive(0, SOURCE, &mut copy, random(2), &mut reply),
        Ok(Received::Reply(_))
    ));
    // The same again, or an earlier timestamp.
    let mut copy = initiation;
    assert_eq!(
        responder.receive(0, SOURCE, &mut copy, random(3), &mut reply),
        Err(WgError::Replay)
    );
    initiator.initiate(0, timestamp(4), random(4)[..36].try_into().unwrap(), &mut initiation);
    assert_eq!(
        responder.receive(0, SOURCE, &mut initiation, random(3), &mut reply),
        Err(WgError::Replay)
    );
    // A stranger, whose MAC1 is right as it knows the responder's public key, isn't the peer.
    let mut stranger = Tunnel::new(&Config {
        private_key: [0x44; 32],
        peer_public_key: responder.public_key(),
        preshared_key: [0x33; 32],
    })
    .unwrap();
    stranger.initiate(0, timestamp(99), random(6)[..36].try_into().unwrap(), &mut initiation);
    assert_eq!(
        responder.receive(0, SOURCE, &mut initiation, random(7), &mut reply),
        Err(WgError::UnknownPeer)
    );
}

#[test]
fn a_wrong_preshared_key_fails_the_handshake() {
    let (mut initiator, _) = pair();
    let mut responder = Tunnel::new(&Config {
        private_key: [0x22; 32],
        peer_public_key: SecretKey::from_bytes([0x11; 32]).public_key(),
        preshared_key: [0x34; 32],
    })
    .unwrap();
    let mut initiation = [0; INITIATION_LEN];
    initiator.initiate(0, timestamp(1), random(1)[..36].try_into().unwrap(), &mut initiation);
    let mut reply = [0; INITIATION_LEN];
    let Ok(Received::Reply(length)) = responder.receive(0, SOURCE, &mut initiation, random(2), &mut reply) else {
        panic!("the responder can't tell yet");
    };
    let mut ignored = [0; INITIATION_LEN];
    assert_eq!(
        initiator.receive(0, SOURCE, &mut reply[..length], random(3), &mut ignored),
        Err(WgError::Unauthentic)
    );
    assert!(!initiator.has_session());
}

/// Under load, an initiation without MAC2 gets a cookie reply, and the next, with MAC2 from it, a response.
#[test]
fn cookies_under_load() {
    let (mut initiator, mut responder) = pair();
    responder.set_under_load(true);
    let mut initiation = [0; INITIATION_LEN];
    initiator.initiate(0, timestamp(1), random(1)[..36].try_into().unwrap(), &mut initiation);
    let mut reply = [0; INITIATION_LEN];
    assert_eq!(
        responder.receive(0, SOURCE, &mut initiation, random(2), &mut reply),
        Err(WgError::NeedsCookie)
    );
    assert_eq!(reply[0], MESSAGE_COOKIE);
    let mut ignored = [0; INITIATION_LEN];
    // A cookie reply bound to another MAC1 isn't taken.
    let mut wrong = reply;
    wrong[40] ^= 1;
    assert_eq!(
        initiator.receive(0, SOURCE, &mut wrong[..COOKIE_LEN], random(3), &mut ignored),
        Err(WgError::Unauthentic)
    );
    assert_eq!(
        initiator.receive(0, SOURCE, &mut reply[..COOKIE_LEN], random(3), &mut ignored),
        Ok(Received::Nothing)
    );
    assert_eq!(initiator.tick(10), Action::Initiate);
    initiator.initiate(10, timestamp(2), random(4)[..36].try_into().unwrap(), &mut initiation);
    assert!(matches!(
        responder.receive(10, SOURCE, &mut initiation, random(5), &mut reply),
        Ok(Received::Reply(_))
    ));
    // From somewhere else, the cookie isn't good.
    initiator.initiate(20, timestamp(3), random(6)[..36].try_into().unwrap(), &mut initiation);
    assert_eq!(
        responder.receive(20, &[10, 0, 2, 16, 0, 1], &mut initiation, random(7), &mut reply),
        Err(WgError::NeedsCookie)
    );
}

#[test]
fn the_timers() {
    let (mut initiator, mut responder) = pair();
    let mut initiation = [0; INITIATION_LEN];
    initiator.initiate(0, timestamp(1), random(1)[..36].try_into().unwrap(), &mut initiation);
    // No answer: sent again after REKEY_TIMEOUT, until REKEY_ATTEMPT_TIME.
    assert_eq!(initiator.tick(REKEY_TIMEOUT - 1), Action::Nothing);
    assert_eq!(initiator.tick(REKEY_TIMEOUT), Action::Initiate);
    initiator.initiate(
        REKEY_TIMEOUT,
        timestamp(2),
        random(2)[..36].try_into().unwrap(),
        &mut initiation,
    );
    assert_eq!(initiator.tick(REKEY_ATTEMPT_TIME), Action::Nothing);
    // A session: rekeyed by the initiator after REKEY_AFTER_TIME, dropped after REJECT_AFTER_TIME.
    let start = 200_000;
    handshake(&mut initiator, &mut responder, start, 3);
    assert_eq!(initiator.tick(start + REKEY_AFTER_TIME - 1), Action::Nothing);
    assert_eq!(initiator.tick(start + REKEY_AFTER_TIME), Action::Initiate);
    let mut out = [0; 64];
    assert!(initiator.encrypt(start + REJECT_AFTER_TIME - 1, b"x", &mut out).is_ok());
    assert_eq!(
        initiator.encrypt(start + REJECT_AFTER_TIME, b"x", &mut out),
        Err(WgError::NoSession)
    );
    // A keepalive from the end that received and has sent nothing since, after KEEPALIVE_TIMEOUT.
    let (mut initiator, mut responder) = pair();
    handshake(&mut initiator, &mut responder, 0, 4);
    let length = initiator.encrypt(100, b"data", &mut out).unwrap();
    let mut ignored = [0; INITIATION_LEN];
    responder
        .receive(100, SOURCE, &mut out[..length], random(8), &mut ignored)
        .unwrap();
    assert_eq!(responder.tick(100 + KEEPALIVE_TIMEOUT - 1), Action::Nothing);
    assert_eq!(responder.tick(100 + KEEPALIVE_TIMEOUT), Action::Keepalive);
    responder.encrypt(100 + KEEPALIVE_TIMEOUT, &[], &mut out).unwrap();
    assert_eq!(responder.tick(100 + KEEPALIVE_TIMEOUT + 1), Action::Nothing);
}

extern crate std;

/// An initiator under load answers a response without MAC2 with a cookie reply, which the responder takes for its
/// next handshake message (§5.4.7).
#[test]
fn a_cookie_reply_to_a_response() {
    let (mut initiator, mut responder) = pair();
    initiator.set_under_load(true);
    let mut initiation = [0; INITIATION_LEN];
    initiator.initiate(0, timestamp(1), random(1)[..36].try_into().unwrap(), &mut initiation);
    let mut reply = [0; INITIATION_LEN];
    let Ok(Received::Reply(length)) = responder.receive(0, SOURCE, &mut initiation, random(2), &mut reply) else {
        panic!("no response");
    };
    let mut cookie = [0; INITIATION_LEN];
    assert_eq!(
        initiator.receive(0, SOURCE, &mut reply[..length], random(3), &mut cookie),
        Err(WgError::NeedsCookie)
    );
    assert!(!responder.has_cookie());
    let mut ignored = [0; INITIATION_LEN];
    assert_eq!(
        responder.receive(0, SOURCE, &mut cookie[..COOKIE_LEN], random(4), &mut ignored),
        Ok(Received::Nothing)
    );
    assert!(responder.has_cookie());
    // Bound to that response's MAC1: the same cookie reply, its MAC1 changed, isn't taken.
    let (mut initiator, mut responder) = pair();
    initiator.set_under_load(true);
    initiator.initiate(0, timestamp(1), random(1)[..36].try_into().unwrap(), &mut initiation);
    let Ok(Received::Reply(length)) = responder.receive(0, SOURCE, &mut initiation, random(2), &mut reply) else {
        panic!("no response");
    };
    let _ = initiator.receive(0, SOURCE, &mut reply[..length], random(3), &mut cookie);
    responder.response = responder.response.map(|(index, mut mac1)| {
        mac1[0] ^= 1;
        (index, mac1)
    });
    assert_eq!(
        responder.receive(0, SOURCE, &mut cookie[..COOKIE_LEN], random(4), &mut ignored),
        Err(WgError::Unauthentic)
    );
}
