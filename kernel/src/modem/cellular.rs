//! A generic cellular modem, after Zephyr's `drivers/modem/modem_cellular.c`: 3GPP TS 27.007's commands on
//! the modem's UART to wake it and learn what it is, `AT+CMUX=0` into 27.010's multiplexer, then on channel
//! 1 a PDP context and registration on the network, and on channel 2 `ATD*99***1#` and PPP, which gives a
//! network interface.
//!
//! Each step is a chat script, and a step that's refused or times out ends the whole of it with the step
//! that failed: there's no retrying a script here, nor power or reset lines to pull.

use super::chat::{self, ABORTS, Hit, Kind, Match, Outcome, Script, Step};
use super::cmux::{self, CmuxError};
use super::pipe::{self, Pipe};
use super::uart;
use crate::net::Interface;
use crate::net::ppp::{self, Ipv4Link, PppError};
use crate::thread;
use crate::time::{self, Timeout};
use hermes_kcore::lwm2m::Text;

/// What's asked of the network.
#[derive(Clone, Copy, Debug)]
pub struct Config {
    pub apn: &'static str,
    /// For PAP or CHAP, if the network asks.
    pub user: &'static [u8],
    pub password: &'static [u8],
    /// How long to wait to be registered on the network.
    pub registration_timeout_ms: u64,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            apn: hermes_config::MODEM_CELLULAR_APN,
            user: b"",
            password: b"",
            registration_timeout_ms: 60_000,
        }
    }
}

/// What the modem said of itself and the network.
#[derive(Clone, Copy, Debug, Default)]
pub struct Info {
    pub manufacturer: Text<32>,
    pub model: Text<32>,
    pub imei: Text<20>,
    pub imsi: Text<20>,
    /// AT+CSQ's RSSI, 0 to 31, or 99 for not known.
    pub rssi: u8,
    /// AT+CEREG's or AT+CREG's: 1 home, 5 roaming.
    pub registration: u8,
}

impl Info {
    pub fn text(bytes: &[u8]) -> &str {
        core::str::from_utf8(bytes).unwrap_or("?")
    }
}

/// Why it couldn't be brought up: the step, and what went wrong with it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CellularError {
    Uart,
    /// A script was aborted, or timed out: which, and how.
    Script {
        script: &'static str,
        outcome: Outcome,
    },
    Cmux(CmuxError),
    /// Never registered on the network in the time allowed.
    NotRegistered,
    Ppp(PppError),
}

/// A modem that's up: its data call's interface and link, and what it said of itself.
pub struct Modem {
    pub interface: Interface,
    pub link: Ipv4Link,
    pub info: Info,
}

const OK: [Match<'static>; 1] = [Match::new(b"OK")];
/// Any line at all: the answer of a command that says only its value, such as AT+CGSN.
const ANY: [Match<'static>; 1] = [Match::new(b"")];

fn script(
    name: &'static str,
    pipe: &dyn Pipe,
    steps: &[Step<'_>],
    timeout_ms: u64,
    hit: &mut dyn FnMut(&Hit<'_>),
) -> Result<(), CellularError> {
    let outcome = chat::run(
        pipe,
        Script {
            steps,
            aborts: &ABORTS,
            timeout_ms,
        },
        &[],
        hit,
    );
    match outcome {
        Outcome::Done => Ok(()),
        _ => Err(CellularError::Script { script: name, outcome }),
    }
}

/// Wakes the modem with AT until it answers, as one just powered may not yet.
fn wake(pipe: &dyn Pipe) -> Result<(), CellularError> {
    for _ in 0..10 {
        if chat::command(pipe, b"AT", 500) == Outcome::Done {
            return Ok(());
        }
    }
    Err(CellularError::Script {
        script: "wake",
        outcome: Outcome::TimedOut,
    })
}

/// The modem's identity, read with 27.007's +CGMI, +CGMM, +CGSN and, with the radio on, +CIMI, each answered
/// by a line of its own and then OK.
fn identify(pipe: &dyn Pipe, info: &mut Info) -> Result<(), CellularError> {
    let steps = [
        Step {
            request: b"ATE0",
            responses: &OK,
            timeout_ms: 1000,
        },
        Step {
            request: b"AT+CMEE=1",
            responses: &OK,
            timeout_ms: 1000,
        },
        Step {
            request: b"AT+CGMI",
            responses: &ANY,
            timeout_ms: 1000,
        },
        Step {
            request: b"",
            responses: &OK,
            timeout_ms: 1000,
        },
        Step {
            request: b"AT+CGMM",
            responses: &ANY,
            timeout_ms: 1000,
        },
        Step {
            request: b"",
            responses: &OK,
            timeout_ms: 1000,
        },
        Step {
            request: b"AT+CGSN",
            responses: &ANY,
            timeout_ms: 1000,
        },
        Step {
            request: b"",
            responses: &OK,
            timeout_ms: 1000,
        },
        // The SIM's IMSI is only to be had with the radio on.
        Step {
            request: b"AT+CFUN=1",
            responses: &OK,
            timeout_ms: 5000,
        },
        Step {
            request: b"AT+CIMI",
            responses: &ANY,
            timeout_ms: 1000,
        },
        Step {
            request: b"",
            responses: &OK,
            timeout_ms: 1000,
        },
    ];
    script("identify", pipe, &steps, 20_000, &mut |hit| {
        if let Kind::Response { step, .. } = hit.kind {
            match step {
                2 => info.manufacturer = Text::from(hit.line),
                4 => info.model = Text::from(hit.line),
                6 => info.imei = Text::from(hit.line),
                9 => info.imsi = Text::from(hit.line),
                _ => {}
            }
        }
    })
}

/// Waits to be registered on the network, by asking AT+CEREG? and AT+CREG? until either says home or roaming.
fn register(pipe: &dyn Pipe, config: &Config, info: &mut Info) -> Result<(), CellularError> {
    let mut context = [0u8; 64];
    let prefix = b"AT+CGDCONT=1,\"IP\",\"";
    let apn = config.apn.as_bytes();
    let length = prefix.len() + apn.len() + 1;
    if length > context.len() {
        return Err(CellularError::NotRegistered);
    }
    context[..prefix.len()].copy_from_slice(prefix);
    context[prefix.len()..prefix.len() + apn.len()].copy_from_slice(apn);
    context[length - 1] = b'"';
    let steps = [Step {
        request: &context[..length],
        responses: &OK,
        timeout_ms: 2000,
    }];
    script("context", pipe, &steps, 2000, &mut |_| {})?;
    let started = time::uptime_millis();
    let status = [Match::with_args(b"+CEREG: ", b","), Match::with_args(b"+CREG: ", b",")];
    loop {
        let mut registered = 0;
        for request in [&b"AT+CEREG?"[..], b"AT+CREG?"] {
            let steps = [
                Step {
                    request,
                    responses: &status,
                    timeout_ms: 1000,
                },
                Step {
                    request: b"",
                    responses: &OK,
                    timeout_ms: 1000,
                },
            ];
            script("registration", pipe, &steps, 2000, &mut |hit| {
                if let Kind::Response { step: 0, .. } = hit.kind {
                    // n,stat: the second argument's the status.
                    let stat = hit.number(1).unwrap_or(0);
                    if stat == 1 || stat == 5 {
                        registered = stat as u8;
                    }
                }
            })?;
            if registered != 0 {
                break;
            }
        }
        if registered != 0 {
            info.registration = registered;
            break;
        }
        if time::uptime_millis() - started > config.registration_timeout_ms {
            return Err(CellularError::NotRegistered);
        }
        thread::sleep(500);
    }
    let quality = [Match::with_args(b"+CSQ: ", b",")];
    let steps = [
        Step {
            request: b"AT+CSQ",
            responses: &quality,
            timeout_ms: 1000,
        },
        Step {
            request: b"",
            responses: &OK,
            timeout_ms: 1000,
        },
    ];
    script("signal", pipe, &steps, 2000, &mut |hit| {
        if let Kind::Response { step: 0, .. } = hit.kind {
            info.rssi = hit.number(0).unwrap_or(99) as u8;
        }
    })
}

/// Brings the modem up, as the module's description says, and waits for PPP to give the interface an address.
pub fn bring_up(config: &Config) -> Result<Modem, CellularError> {
    let line = uart::open().map_err(|_| CellularError::Uart)?;
    let mut info = Info::default();
    pipe::drain(line, 100);
    wake(line)?;
    identify(line, &mut info)?;
    let steps = [Step {
        request: b"AT+CMUX=0",
        responses: &OK,
        timeout_ms: 2000,
    }];
    script("cmux", line, &steps, 2000, &mut |_| {})?;
    cmux::connect(line, Timeout::from_millis(5000)).map_err(CellularError::Cmux)?;
    let at = cmux::open(1, Timeout::from_millis(5000)).map_err(CellularError::Cmux)?;
    let data = cmux::open(2, Timeout::from_millis(5000)).map_err(CellularError::Cmux)?;
    // The modem may say something on a new channel before it's asked anything.
    pipe::drain(at, 50);
    wake(at)?;
    register(at, config, &mut info)?;
    let connect = [Match::new(b"CONNECT")];
    let steps = [Step {
        request: b"ATD*99***1#",
        responses: &connect,
        timeout_ms: 10_000,
    }];
    script("dial", data, &steps, 10_000, &mut |_| {})?;
    let interface = ppp::start(data, config.user, config.password).map_err(CellularError::Ppp)?;
    let link = ppp::wait_up(Timeout::from_millis(30_000)).map_err(CellularError::Ppp)?;
    Ok(Modem { interface, link, info })
}

/// Ends the data call and the multiplexer: PPP's Terminate, then CMUX's close down.
pub fn shut_down() -> Result<(), CellularError> {
    ppp::stop(Timeout::from_millis(10_000)).map_err(CellularError::Ppp)?;
    cmux::disconnect(Timeout::from_millis(5000)).map_err(CellularError::Cmux)
}
