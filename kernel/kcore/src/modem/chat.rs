//! Chat scripts, after Zephyr's `modem_chat`: a request sent, then lines read until one matches what's
//! expected of it, or one of the script's aborts, or time runs out. V.250's lines end in a carriage
//! return, and a line feed may follow; what's between is matched against each [`Match`]'s text, and what
//! follows that is split into arguments at its separators, for the caller to read: `+CEREG: 0,1` matched by
//! `+CEREG: ` gives `0` and `1`.
//!
//! Lines that match none of the step's responses, nor an abort, are offered to the unsolicited matches
//! instead, which is how a URC that arrives in the middle of a script still gets seen. A step with no
//! responses doesn't wait for a line: it waits its whole timeout, then the script carries on, as a pause.

/// The most arguments a line is split into; any after are in the last.
pub const MAX_ARGS: usize = 8;

/// What a line has to start with, and how to split what follows.
#[derive(Clone, Copy, Debug)]
pub struct Match<'a> {
    pub text: &'a [u8],
    pub separators: &'a [u8],
    /// `?` in `text` stands for any one byte.
    pub wildcards: bool,
}

impl<'a> Match<'a> {
    pub const fn new(text: &'a [u8]) -> Self {
        Self {
            text,
            separators: b"",
            wildcards: false,
        }
    }

    pub const fn with_args(text: &'a [u8], separators: &'a [u8]) -> Self {
        Self {
            text,
            separators,
            wildcards: false,
        }
    }

    fn matches(&self, line: &[u8]) -> bool {
        line.len() >= self.text.len()
            && self
                .text
                .iter()
                .zip(line)
                .all(|(want, got)| want == got || (self.wildcards && *want == b'?'))
    }
}

/// One request, and what's to come back for it.
#[derive(Clone, Copy, Debug)]
pub struct Step<'a> {
    /// Sent with a carriage return after it. Empty sends nothing.
    pub request: &'a [u8],
    /// Any of these ends the step. None makes it a pause of `timeout_ms`.
    pub responses: &'a [Match<'a>],
    pub timeout_ms: u64,
}

/// A sequence of steps, and what aborts any of them.
#[derive(Clone, Copy, Debug)]
pub struct Script<'a> {
    pub steps: &'a [Step<'a>],
    pub aborts: &'a [Match<'a>],
    /// For the whole of it, whatever each step allows.
    pub timeout_ms: u64,
}

/// What a line was found to be.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    /// The `n`th response of step `step`.
    Response {
        step: usize,
        index: usize,
    },
    Abort(usize),
    Unsolicited(usize),
}

/// A line that matched, and its arguments.
#[derive(Clone, Copy, Debug)]
pub struct Hit<'l> {
    pub kind: Kind,
    pub line: &'l [u8],
    args: [&'l [u8]; MAX_ARGS],
    count: usize,
}

impl<'l> Hit<'l> {
    pub fn args(&self) -> &[&'l [u8]] {
        &self.args[..self.count]
    }

    /// An argument read as a decimal number.
    pub fn number(&self, index: usize) -> Option<i64> {
        let arg = self.args().get(index)?;
        let text = core::str::from_utf8(arg).ok()?;
        text.trim().trim_matches('"').parse().ok()
    }
}

fn split<'l>(line: &'l [u8], separators: &[u8]) -> ([&'l [u8]; MAX_ARGS], usize) {
    let mut args: [&[u8]; MAX_ARGS] = [&[]; MAX_ARGS];
    if line.is_empty() {
        return (args, 0);
    }
    let mut count = 0;
    let mut rest = line;
    while count < MAX_ARGS - 1 {
        match rest.iter().position(|b| separators.contains(b)) {
            Some(at) => {
                args[count] = &rest[..at];
                rest = &rest[at + 1..];
                count += 1;
            }
            None => break,
        }
    }
    args[count] = rest;
    (args, count + 1)
}

/// How a script stands.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Outcome {
    Running,
    Done,
    /// One of its aborts matched: by index.
    Aborted(usize),
    TimedOut,
}

/// Runs one script at a time, and the unsolicited matches all the time. `LINE` is the longest line kept:
/// a longer one is cut short and matched as far as it goes.
pub struct Chat<'a, const LINE: usize> {
    script: Option<Script<'a>>,
    unsolicited: &'a [Match<'a>],
    step: usize,
    step_deadline: u64,
    script_deadline: u64,
    outcome: Outcome,
    line: [u8; LINE],
    length: usize,
}

type Send<'o> = &'o mut dyn FnMut(&[u8]);

impl<'a, const LINE: usize> Chat<'a, LINE> {
    pub const fn new(unsolicited: &'a [Match<'a>]) -> Self {
        Self {
            script: None,
            unsolicited,
            step: 0,
            step_deadline: 0,
            script_deadline: 0,
            outcome: Outcome::Done,
            line: [0; LINE],
            length: 0,
        }
    }

    pub fn outcome(&self) -> Outcome {
        self.outcome
    }

    /// Which step it's on.
    pub fn step(&self) -> usize {
        self.step
    }

    /// Starts a script, sending its first request.
    pub fn start(&mut self, script: Script<'a>, now: u64, send: Send<'_>) {
        self.script = Some(script);
        self.script_deadline = now.saturating_add(script.timeout_ms);
        self.outcome = Outcome::Running;
        self.begin(0, now, send);
    }

    /// Stops the script, as though it were done, without sending anything.
    pub fn cancel(&mut self) {
        self.script = None;
        self.outcome = Outcome::Done;
    }

    fn begin(&mut self, step: usize, now: u64, send: Send<'_>) {
        let Some(script) = self.script else { return };
        self.step = step;
        let Some(next) = script.steps.get(step) else {
            self.script = None;
            self.outcome = Outcome::Done;
            return;
        };
        if !next.request.is_empty() {
            send(next.request);
            send(b"\r");
        }
        self.step_deadline = now.saturating_add(next.timeout_ms);
    }

    /// When it next has to be polled, while it's running.
    pub fn deadline(&self) -> Option<u64> {
        (self.outcome == Outcome::Running).then(|| self.step_deadline.min(self.script_deadline))
    }

    /// Time passing: a step's or the script's timeout, or a pause's end.
    pub fn poll(&mut self, now: u64, send: Send<'_>) -> Outcome {
        let Some(script) = self.script else {
            return self.outcome;
        };
        if now >= self.script_deadline {
            self.script = None;
            self.outcome = Outcome::TimedOut;
        } else if now >= self.step_deadline {
            if script.steps[self.step].responses.is_empty() {
                self.begin(self.step + 1, now, send);
            } else {
                self.script = None;
                self.outcome = Outcome::TimedOut;
            }
        }
        self.outcome
    }

    /// Bytes from the modem. Each line that matches anything is shown to `hit` before the script moves on.
    pub fn feed(&mut self, bytes: &[u8], now: u64, send: Send<'_>, hit: &mut dyn FnMut(&Hit<'_>)) -> Outcome {
        for byte in bytes {
            match byte {
                b'\r' | b'\n' => {
                    if self.length > 0 {
                        let length = core::mem::take(&mut self.length);
                        let line = self.line;
                        self.line_done(&line[..length], now, send, hit);
                    }
                }
                _ => {
                    if self.length < LINE {
                        self.line[self.length] = *byte;
                        self.length += 1;
                    }
                }
            }
        }
        self.outcome
    }

    fn line_done(&mut self, line: &[u8], now: u64, send: Send<'_>, hit: &mut dyn FnMut(&Hit<'_>)) {
        let report = |kind: Kind, m: &Match<'_>, hit: &mut dyn FnMut(&Hit<'_>)| {
            let (args, count) = split(&line[m.text.len().min(line.len())..], m.separators);
            hit(&Hit {
                kind,
                line,
                args,
                count,
            });
        };
        if let Some(script) = self.script {
            if let Some(index) = script.aborts.iter().position(|m| m.matches(line)) {
                report(Kind::Abort(index), &script.aborts[index], hit);
                self.script = None;
                self.outcome = Outcome::Aborted(index);
                return;
            }
            let step = &script.steps[self.step];
            if let Some(index) = step.responses.iter().position(|m| m.matches(line)) {
                report(Kind::Response { step: self.step, index }, &step.responses[index], hit);
                self.begin(self.step + 1, now, send);
                return;
            }
        }
        if let Some(index) = self.unsolicited.iter().position(|m| m.matches(line)) {
            report(Kind::Unsolicited(index), &self.unsolicited[index], hit);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::string::String;
    use std::vec::Vec;

    const OK: Match<'static> = Match::new(b"OK");
    const ABORTS: [Match<'static>; 3] = [
        Match::new(b"ERROR"),
        Match::new(b"+CME ERROR"),
        Match::new(b"NO CARRIER"),
    ];

    fn run<'a>(chat: &mut Chat<'a, 64>, bytes: &[u8], now: u64, sent: &mut Vec<u8>, hits: &mut Vec<String>) -> Outcome {
        chat.feed(bytes, now, &mut |b| sent.extend_from_slice(b), &mut |h| {
            let args: Vec<String> = h
                .args()
                .iter()
                .map(|a| String::from_utf8_lossy(a).into_owned())
                .collect();
            hits.push(std::format!("{:?} {}", h.kind, args.join("|")));
        })
    }

    #[test]
    fn a_script_through_to_the_end() {
        let imei = [Match::with_args(b"", b"")];
        let steps = [
            Step {
                request: b"AT",
                responses: &[OK],
                timeout_ms: 100,
            },
            Step {
                request: b"AT+CGSN",
                responses: &imei,
                timeout_ms: 100,
            },
            Step {
                request: b"",
                responses: &[OK],
                timeout_ms: 100,
            },
        ];
        let script = Script {
            steps: &steps,
            aborts: &ABORTS,
            timeout_ms: 1000,
        };
        let mut chat = Chat::<64>::new(&[]);
        let (mut sent, mut hits) = (Vec::new(), Vec::new());
        chat.start(script, 0, &mut |b| sent.extend_from_slice(b));
        assert_eq!(sent, b"AT\r");
        assert_eq!(run(&mut chat, b"\r\nO", 1, &mut sent, &mut hits), Outcome::Running);
        assert_eq!(run(&mut chat, b"K\r\n", 2, &mut sent, &mut hits), Outcome::Running);
        assert_eq!(sent, b"AT\rAT+CGSN\r");
        assert_eq!(
            run(&mut chat, b"\r\n356938035643809\r\n\r\nOK\r\n", 3, &mut sent, &mut hits),
            Outcome::Done
        );
        assert_eq!(hits[1], "Response { step: 1, index: 0 } 356938035643809");
    }

    #[test]
    fn an_abort_ends_it_whatever_step() {
        let steps = [Step {
            request: b"AT+CFUN=1",
            responses: &[OK],
            timeout_ms: 100,
        }];
        let script = Script {
            steps: &steps,
            aborts: &ABORTS,
            timeout_ms: 1000,
        };
        let mut chat = Chat::<64>::new(&[]);
        let (mut sent, mut hits) = (Vec::new(), Vec::new());
        chat.start(script, 0, &mut |b| sent.extend_from_slice(b));
        assert_eq!(
            run(&mut chat, b"+CME ERROR: 10\r\n", 1, &mut sent, &mut hits),
            Outcome::Aborted(1)
        );
        assert_eq!(hits[0], "Abort(1) : 10");
        // Nothing after counts.
        assert_eq!(run(&mut chat, b"OK\r\n", 2, &mut sent, &mut hits), Outcome::Aborted(1));
    }

    #[test]
    fn timeouts_of_a_step_and_of_the_script_and_a_pause() {
        let steps = [
            Step {
                request: b"",
                responses: &[],
                timeout_ms: 50,
            },
            Step {
                request: b"AT",
                responses: &[OK],
                timeout_ms: 100,
            },
        ];
        let script = Script {
            steps: &steps,
            aborts: &ABORTS,
            timeout_ms: 1000,
        };
        let mut chat = Chat::<64>::new(&[]);
        let mut sent = Vec::new();
        chat.start(script, 0, &mut |b| sent.extend_from_slice(b));
        assert!(sent.is_empty(), "a pause sends nothing");
        assert_eq!(chat.deadline(), Some(50));
        assert_eq!(chat.poll(49, &mut |b| sent.extend_from_slice(b)), Outcome::Running);
        assert_eq!(chat.poll(50, &mut |b| sent.extend_from_slice(b)), Outcome::Running);
        assert_eq!(sent, b"AT\r");
        assert_eq!(chat.poll(149, &mut |_| {}), Outcome::Running);
        assert_eq!(chat.poll(150, &mut |_| {}), Outcome::TimedOut);

        let long = [Step {
            request: b"AT",
            responses: &[OK],
            timeout_ms: 5000,
        }];
        chat.start(
            Script {
                steps: &long,
                aborts: &ABORTS,
                timeout_ms: 300,
            },
            0,
            &mut |_| {},
        );
        assert_eq!(chat.deadline(), Some(300));
        assert_eq!(chat.poll(300, &mut |_| {}), Outcome::TimedOut);
    }

    #[test]
    fn unsolicited_lines_in_the_middle_and_wildcards() {
        let urcs = [Match::with_args(b"+CEREG: ", b","), Match::with_args(b"+CREG: ", b",")];
        let connect = [Match {
            text: b"CONNECT ????",
            separators: b"",
            wildcards: true,
        }];
        let steps = [Step {
            request: b"ATD*99#",
            responses: &connect,
            timeout_ms: 100,
        }];
        let script = Script {
            steps: &steps,
            aborts: &ABORTS,
            timeout_ms: 1000,
        };
        let mut chat = Chat::<64>::new(&urcs);
        let (mut sent, mut hits) = (Vec::new(), Vec::new());
        chat.start(script, 0, &mut |b| sent.extend_from_slice(b));
        run(
            &mut chat,
            b"+CEREG: 5,\"1A2B\",\"01C3\",7\r\nCONNECT\r\n",
            1,
            &mut sent,
            &mut hits,
        );
        assert_eq!(
            chat.outcome(),
            Outcome::Running,
            "CONNECT alone is too short for the wildcards"
        );
        run(&mut chat, b"CONNECT 9600\r", 2, &mut sent, &mut hits);
        assert_eq!(chat.outcome(), Outcome::Done);
        assert_eq!(hits[0], "Unsolicited(0) 5|\"1A2B\"|\"01C3\"|7");
        // Seen with no script running too.
        run(&mut chat, b"+CREG: 1\r", 3, &mut sent, &mut hits);
        assert_eq!(hits.last().unwrap(), "Unsolicited(1) 1");
    }

    #[test]
    fn arguments_and_numbers() {
        let (args, count) = split(b"1,\"abc\",3,4", b",");
        assert_eq!(count, 4);
        assert_eq!(args[1], b"\"abc\"");
        let hit = Hit {
            kind: Kind::Unsolicited(0),
            line: b"",
            args,
            count,
        };
        assert_eq!(hit.number(0), Some(1));
        assert_eq!(hit.number(1), None);
        assert_eq!(hit.number(3), Some(4));
        let (_, count) = split(b"1,2,3,4,5,6,7,8,9,10", b",");
        assert_eq!(count, MAX_ARGS);
    }
}
