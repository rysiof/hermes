//! Telnet's network virtual terminal, RFC 854 and 855, for a shell on a TCP connection: Zephyr's
//! `SHELL_BACKEND_TELNET`, with its option negotiation done in full rather than left out.
//!
//! The server says it will echo (RFC 857) and suppress go-ahead (RFC 858) as soon as a client connects, which puts
//! a client like `telnet` into character mode, so that the shell's own line editing works. Other options are
//! refused: `DO x` gets `WONT x` and `WILL x` gets `DONT x`. A request for what's already so isn't answered, as RFC
//! 854 asks, so that two ends can't answer each other for ever; a request to stop echoing or suppressing go-ahead
//! is accepted with `WONT`, as RFC 854 requires and Zephyr's backend does, and the shell then echoes nothing that's
//! typed. Subnegotiations are skipped whole.
//!
//! In data, `IAC IAC` is a 255; going out, a 255 is doubled. A carriage return is the end of a line whatever comes
//! after it, so the `NUL` or `LF` that RFC 854 has follow it is dropped: the shell sees one Enter for `CR LF`.

/// Interpret As Command.
pub const IAC: u8 = 255;
pub const DONT: u8 = 254;
pub const DO: u8 = 253;
pub const WONT: u8 = 252;
pub const WILL: u8 = 251;
/// Subnegotiation begins.
pub const SB: u8 = 250;
/// Subnegotiation ends.
pub const SE: u8 = 240;
/// Option 1, echo.
pub const ECHO: u8 = 1;
/// Option 3, suppress go-ahead.
pub const SGA: u8 = 3;

/// What the server sends first.
pub const GREETING: [u8; 6] = [IAC, WILL, ECHO, IAC, WILL, SGA];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum State {
    Data,
    /// A CR was the last data: a NUL or LF straight after is part of it.
    AfterCr,
    Iac,
    /// WILL, WONT, DO or DONT, waiting for its option.
    Option(u8),
    Sub,
    SubIac,
}

/// What a received byte came to.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Input {
    /// Nothing for the shell.
    None,
    /// A byte of data.
    Data(u8),
    /// Three bytes to send back.
    Reply([u8; 3]),
}

/// One connection's receiving side, and the two options the server has on, which start on, by the greeting.
#[derive(Clone, Copy, Debug)]
pub struct Decoder {
    state: State,
    echo: bool,
    sga: bool,
}

impl Decoder {
    pub const fn new() -> Self {
        Self {
            state: State::Data,
            echo: true,
            sga: true,
        }
    }

    /// Whether the server echoes what's typed, as it does until the client says `DONT ECHO`.
    pub const fn echo(&self) -> bool {
        self.echo
    }

    /// Whether go-ahead is suppressed, until the client says `DONT SUPPRESS-GO-AHEAD`.
    pub const fn suppress_go_ahead(&self) -> bool {
        self.sga
    }

    /// The answer to a request about an option, if one's due, with the server's own options changed as asked. Echo
    /// and suppressing go-ahead are the server's to do, and nothing else.
    fn reply(&mut self, verb: u8, option: u8) -> Option<u8> {
        let ours = match option {
            ECHO => Some(&mut self.echo),
            SGA => Some(&mut self.sga),
            _ => None,
        };
        match (verb, ours) {
            // Asked for what's already so: no answer, or the two ends could go round for ever (RFC 854).
            (DO, Some(on)) if *on => None,
            (DO, Some(on)) => {
                *on = true;
                Some(WILL)
            }
            (DO, None) => Some(WONT),
            // Asked to stop: a request to disable an option is always accepted, and confirmed once.
            (DONT, Some(on)) if *on => {
                *on = false;
                Some(WONT)
            }
            (DONT, _) => None,
            // The client offering to do something: suppressing go-ahead is welcome, and nothing else is.
            (WILL, _) if option == SGA => Some(DO),
            (WILL, _) => Some(DONT),
            // It won't: nothing was asked of it.
            _ => None,
        }
    }

    /// Takes the next byte from the client.
    pub fn feed(&mut self, byte: u8) -> Input {
        match self.state {
            State::Data | State::AfterCr => {
                let after_cr = self.state == State::AfterCr;
                self.state = State::Data;
                match byte {
                    IAC => {
                        self.state = State::Iac;
                        Input::None
                    }
                    0 | b'\n' if after_cr => Input::None,
                    b'\r' => {
                        self.state = State::AfterCr;
                        Input::Data(b'\r')
                    }
                    _ => Input::Data(byte),
                }
            }
            State::Iac => {
                self.state = State::Data;
                match byte {
                    IAC => Input::Data(IAC),
                    WILL | WONT | DO | DONT => {
                        self.state = State::Option(byte);
                        Input::None
                    }
                    SB => {
                        self.state = State::Sub;
                        Input::None
                    }
                    // NOP, data mark, break, interrupt, abort output, are you there, erase: nothing here.
                    _ => Input::None,
                }
            }
            State::Option(verb) => {
                self.state = State::Data;
                match self.reply(verb, byte) {
                    Some(answer) => Input::Reply([IAC, answer, byte]),
                    None => Input::None,
                }
            }
            State::Sub => {
                if byte == IAC {
                    self.state = State::SubIac;
                }
                Input::None
            }
            State::SubIac => {
                self.state = match byte {
                    SE => State::Data,
                    _ => State::Sub,
                };
                Input::None
            }
        }
    }
}

impl Default for Decoder {
    fn default() -> Self {
        Self::new()
    }
}

/// Writes `data` as NVT data, doubling each 255, into `out`, saying how much of each it used: stops short, at a
/// whole byte, when `out` hasn't room.
pub fn escape(data: &[u8], out: &mut [u8]) -> (usize, usize) {
    let mut written = 0;
    for (taken, &byte) in data.iter().enumerate() {
        let need = if byte == IAC { 2 } else { 1 };
        if written + need > out.len() {
            return (taken, written);
        }
        out[written] = byte;
        if byte == IAC {
            out[written + 1] = IAC;
        }
        written += need;
    }
    (data.len(), written)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec::Vec;

    fn run(bytes: &[u8]) -> (Vec<u8>, Vec<[u8; 3]>) {
        let mut decoder = Decoder::new();
        let mut data = Vec::new();
        let mut replies = Vec::new();
        for &byte in bytes {
            match decoder.feed(byte) {
                Input::Data(b) => data.push(b),
                Input::Reply(r) => replies.push(r),
                Input::None => {}
            }
        }
        (data, replies)
    }

    #[test]
    fn doubled_iac_is_data_and_commands_are_not() {
        let (data, replies) = run(&[b'a', IAC, IAC, b'b', IAC, 241, b'c', IAC, DO, 24, b'd']);
        assert_eq!(data, [b'a', IAC, b'b', b'c', b'd']);
        assert_eq!(replies, [[IAC, WONT, 24]]);
    }

    #[test]
    fn options_are_answered_once() {
        let (_, replies) = run(&[
            IAC, DO, ECHO, IAC, DO, SGA, IAC, WILL, 31, IAC, WILL, SGA, IAC, DONT, ECHO, IAC, WONT, 5,
        ]);
        assert_eq!(replies, [[IAC, DONT, 31], [IAC, DO, SGA], [IAC, WONT, ECHO]]);
    }

    #[test]
    fn a_request_to_stop_is_accepted_and_confirmed_once() {
        let mut decoder = Decoder::new();
        let mut replies = Vec::new();
        for &byte in &[
            IAC, DONT, ECHO, IAC, DONT, ECHO, IAC, DONT, SGA, IAC, DO, ECHO, IAC, DO, ECHO,
        ] {
            if let Input::Reply(reply) = decoder.feed(byte) {
                replies.push(reply);
            }
            if replies.len() == 1 {
                assert!(!decoder.echo());
            }
        }
        assert_eq!(replies, [[IAC, WONT, ECHO], [IAC, WONT, SGA], [IAC, WILL, ECHO]]);
        assert!(decoder.echo());
        assert!(!decoder.suppress_go_ahead());
    }

    #[test]
    fn subnegotiation_is_skipped_with_its_own_iacs() {
        let (data, replies) = run(&[b'x', IAC, SB, 31, 0, 80, IAC, IAC, 24, IAC, SE, b'y']);
        assert_eq!(data, [b'x', b'y']);
        assert!(replies.is_empty());
    }

    #[test]
    fn a_line_ends_once_whatever_follows_cr() {
        assert_eq!(run(b"ab\r\ncd\r\0ef\rg\n\n").0, b"ab\rcd\ref\rg\n\n");
        // A command between CR and LF doesn't make the LF a second line.
        assert_eq!(run(&[b'\r', IAC, 241, b'\n']).0, b"\r\n");
    }

    #[test]
    fn escaping_doubles_255_and_stops_at_a_whole_byte() {
        let mut out = [0; 8];
        assert_eq!(escape(&[1, IAC, 2], &mut out), (3, 4));
        assert_eq!(&out[..4], &[1, IAC, IAC, 2]);
        let mut out = [0; 2];
        assert_eq!(escape(&[1, IAC], &mut out), (1, 1));
        // And what comes out reads back as what went in.
        let all: Vec<u8> = (0..=255).collect();
        let mut out = [0; 600];
        let (_, n) = escape(&all, &mut out);
        let mut decoder = Decoder::new();
        let back: Vec<u8> = out[..n]
            .iter()
            .filter_map(|&b| match decoder.feed(b) {
                Input::Data(d) => Some(d),
                _ => None,
            })
            .collect();
        // A CR is followed by 14 here, which isn't dropped.
        assert_eq!(back, all);
    }
}
