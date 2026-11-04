//! Chat scripts run over a pipe, after Zephyr's `modem_chat`, in the caller's thread: it sends each request,
//! reads lines and waits, until the script's done, aborted or out of time. What matches what is
//! `hermes_kcore::modem::chat`'s.

use super::pipe::{self, Pipe};
use crate::time::{self, Timeout};
pub use hermes_kcore::modem::chat::{Chat, Hit, Kind, Match, Outcome, Script, Step};

/// The longest line kept.
pub const LINE: usize = 256;

/// Runs `script` on `pipe` to its end, showing `hit` each line that matched something, the script's or
/// `unsolicited`.
pub fn run(pipe: &dyn Pipe, script: Script<'_>, unsolicited: &[Match<'_>], hit: &mut dyn FnMut(&Hit<'_>)) -> Outcome {
    let mut chat = Chat::<'_, LINE>::new(unsolicited);
    let mut send = |bytes: &[u8]| {
        pipe.write(bytes);
    };
    chat.start(script, time::uptime_millis(), &mut send);
    let mut buffer = [0; 128];
    loop {
        let outcome = chat.poll(time::uptime_millis(), &mut send);
        if outcome != Outcome::Running {
            return outcome;
        }
        let wait = chat
            .deadline()
            .map_or(Timeout::from_millis(100), |at| Timeout::from_millis(at.saturating_sub(time::uptime_millis()).max(1)));
        let count = pipe::read(pipe, &mut buffer, wait);
        if count > 0 {
            let outcome = chat.feed(&buffer[..count], time::uptime_millis(), &mut send, hit);
            if outcome != Outcome::Running {
                return outcome;
            }
        }
    }
}

/// The aborts every AT script has: V.250's and 27.007's errors, and a call that didn't happen.
pub const ABORTS: [Match<'static>; 5] = [
    Match::new(b"ERROR"),
    Match::new(b"+CME ERROR"),
    Match::new(b"NO CARRIER"),
    Match::new(b"BUSY"),
    Match::new(b"NO DIALTONE"),
];

/// One command expected to answer OK, within `timeout_ms`.
pub fn command(pipe: &dyn Pipe, request: &[u8], timeout_ms: u64) -> Outcome {
    let steps = [Step {
        request,
        responses: &[Match::new(b"OK")],
        timeout_ms,
    }];
    run(
        pipe,
        Script {
            steps: &steps,
            aborts: &ABORTS,
            timeout_ms,
        },
        &[],
        &mut |_| {},
    )
}
