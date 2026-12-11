//! hawkBit, `HAWKBIT`: `tools/net_peer`'s DDI server, on Python's http.server through QEMU's slirp, with nothing to do,
//! then a deployment whose artifact is what it says, then one whose artifact has a byte changed, and one a byte short.
//! The server checks each feedback for the shape DDI gives it and for the action it's about; this checks what it
//! was told, and that only the artifact that's what it says was handed over.
#![no_std]
#![no_main]

extern crate alloc;

use alloc::vec;
use hermes::hawkbit::{self, HawkbitError, Outcome};

include!("common.rs");

const CONTROLLER: &str = "hermes-test";
const SIZE: usize = 6000;

fn probe(installed: &mut Option<u32>) -> hawkbit::Probe {
    let mut scratch = vec![0u8; 16 * 1024];
    let address = service("hawkbit");
    let mut host = [0; 32];
    // The server's name as it's configured, here its address, which the peer checks each request's Host header for.
    let host = format_into(&mut host, format_args!("{address}"));
    let server = hawkbit::Server { address, host };
    hawkbit::probe(server, CONTROLLER, &mut scratch, |artifact| {
        *installed = Some(artifact.len() as u32);
        true
    })
    .unwrap()
}

/// A new deployment, by the peer, and its action's number.
fn deploy(mode: &str) -> u32 {
    let mut question = [0; 64];
    let question = format_into(&mut question, format_args!("hawkbit-deploy {mode} {SIZE}"));
    let mut answer = [0; 256];
    let line = ask(question, &mut answer);
    line.strip_prefix("action=")
        .unwrap()
        .split(' ')
        .next()
        .unwrap()
        .parse()
        .unwrap()
}

/// Whether the last feedback the server had was this, for this action.
fn told(action: u32, finished: &str) {
    let mut answer = [0; 1024];
    let line = ask("hawkbit-feedback", &mut answer);
    let mut expected = [0; 128];
    let expected = format_into(
        &mut expected,
        format_args!("action={action} execution=closed finished={finished} "),
    );
    assert!(line.starts_with(expected), "{line}");
}

hermes::ktest! {
    fn nothing_to_do_is_nothing_done() {
        let mut answer = [0; 1024];
        let before = alloc::string::String::from(ask("hawkbit-feedback", &mut answer));
        let mut installed = None;
        let probe = probe(&mut installed);
        assert_eq!(probe.outcome, Outcome::NoUpdate);
        assert_eq!(probe.sleep, Some(300));
        assert_eq!(installed, None);
        assert_eq!(ask("hawkbit-feedback", &mut answer), before);
    }

    fn a_good_artifact_is_taken_and_said_to_be() {
        let action = deploy("good");
        let mut installed = None;
        assert_eq!(probe(&mut installed).outcome, Outcome::Installed);
        assert_eq!(installed, Some(SIZE as u32));
        told(action, "success");
        // Closed, so there's nothing more.
        assert_eq!(probe(&mut installed).outcome, Outcome::NoUpdate);
    }

    fn a_changed_or_short_artifact_is_refused_and_said_to_be() {
        let action = deploy("corrupt");
        let mut installed = None;
        assert_eq!(probe(&mut installed).outcome, Outcome::Rejected(HawkbitError::Hash));
        assert_eq!(installed, None);
        told(action, "failure");
        let action = deploy("short");
        assert_eq!(probe(&mut installed).outcome, Outcome::Rejected(HawkbitError::Size));
        assert_eq!(installed, None);
        told(action, "failure");
    }
}

hermes::ktest_main!("hawkbit");
