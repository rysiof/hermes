//! A hawkBit client, after Zephyr's `subsys/mgmt/hawkbit`: [`probe`] asks the server's Direct Device Integration API
//! whether there's a deployment for this controller, and if there is downloads its artifact, checks it's the size
//! and SHA-256 the deployment says, hands it to the caller, and tells the server how that went. The protocol is
//! `hermes_kcore::hawkbit`'s.
//!
//! ```ignore
//! let mut scratch = vec![0; 16 * 1024];
//! let server = hawkbit::Server { address, host: "hawkbit.example.com:8080" };
//! match hawkbit::probe(server, "hermes-1", &mut scratch, |artifact| install(artifact)) { ... }
//! ```
//!
//! Plain HTTP, and the whole artifact in the caller's buffer: it isn't streamed into the secondary slot as
//! Zephyr's is, so what's done with it is the caller's. Polling, as Zephyr's `hawkbit_autohandler`, is the
//! caller's too, by [`Probe::sleep`]. No configuration data, cancelation, or TLS. See §7.76 of the design.

use crate::net::http::{self, ExchangeError};
use crate::time::Timeout;
use core::net::SocketAddr;
use hermes_crypto::hash::Sha256;
pub use hermes_kcore::hawkbit::HawkbitError;
use hermes_kcore::hawkbit::{self as ddi};

/// `CONFIG_HAWKBIT_TENANT`.
pub const TENANT: &str = hermes_config::HAWKBIT_TENANT;
const TIMEOUT: Timeout = Timeout::from_millis(30_000);

/// The server: where to connect, and its name, which each request's `Host` header gives, as Zephyr's
/// `HAWKBIT_SERVER` and `HAWKBIT_PORT` say them.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Server<'a> {
    pub address: SocketAddr,
    /// `host` or `host:port`.
    pub host: &'a str,
}

/// Why a probe came to nothing.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Error {
    /// The server couldn't be reached, or said something that isn't HTTP.
    Http(ExchangeError),
    /// It answered with this status where 200 was wanted.
    Status(u16),
    /// What it said couldn't be used.
    Ddi(HawkbitError),
    /// The controller's id or the tenant can't be put in a path.
    BadName,
}

impl From<ExchangeError> for Error {
    fn from(error: ExchangeError) -> Self {
        Self::Http(error)
    }
}

impl From<HawkbitError> for Error {
    fn from(error: HawkbitError) -> Self {
        Self::Ddi(error)
    }
}

/// What a probe did.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Outcome {
    /// There was nothing to do.
    NoUpdate,
    /// An artifact came, was checked and was taken, and the server's been told.
    Installed,
    /// An artifact came that wasn't what the deployment said, and the server's been told it failed. The caller
    /// was never given it.
    Rejected(HawkbitError),
    /// The caller didn't take it, and the server's been told so.
    Refused,
}

/// A probe's outcome, and how long the server would have the next one wait.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Probe {
    pub outcome: Outcome,
    /// Seconds, if the server said.
    pub sleep: Option<u32>,
}

fn get<'a>(server: Server<'_>, path: &str, out: &'a mut [u8]) -> Result<&'a [u8], Error> {
    let response = http::request(server.address, "GET", server.host, path, &[], out, TIMEOUT)?;
    if response.status != 200 {
        return Err(Error::Status(response.status));
    }
    Ok(&out[..response.length])
}

/// Asks once, and does what's asked. `scratch` holds each answer in turn, and the artifact, so it has to be as big
/// as that. `install` is given an artifact that's been checked, and says whether it took it.
pub fn probe(
    server: Server<'_>,
    controller: &str,
    scratch: &mut [u8],
    install: impl FnOnce(&[u8]) -> bool,
) -> Result<Probe, Error> {
    let mut path = [0u8; ddi::TEXT];
    let base_path = ddi::base_path(&mut path, TENANT, controller).ok_or(Error::BadName)?;
    let text = get(server, base_path, scratch)?;
    let base = ddi::parse_base(core::str::from_utf8(text).map_err(|_| Error::Ddi(HawkbitError::Missing))?)?;
    let Some(deployment_path) = base.deployment else {
        return Ok(Probe {
            outcome: Outcome::NoUpdate,
            sleep: base.sleep,
        });
    };
    let text = get(server, deployment_path.as_str(), scratch)?;
    let deployment = ddi::parse_deployment(core::str::from_utf8(text).map_err(|_| Error::Ddi(HawkbitError::Missing))?)?;
    // Where feedback goes: the deployment's link, without the query that came with it.
    let feedback_base = deployment_path.as_str().split('?').next().unwrap_or("");

    let artifact = get(server, deployment.download.as_str(), scratch)?;
    let mut sha = Sha256::new();
    sha.update(artifact);
    let outcome = match ddi::check_artifact(&deployment, artifact.len(), &sha.finish()) {
        Err(error) => Outcome::Rejected(error),
        Ok(()) if install(artifact) => Outcome::Installed,
        Ok(()) => Outcome::Refused,
    };
    let (success, detail) = match outcome {
        Outcome::Installed => (true, "installed"),
        Outcome::Rejected(HawkbitError::Hash) => (false, "SHA-256 mismatch"),
        Outcome::Rejected(HawkbitError::Size) => (false, "size mismatch"),
        Outcome::Rejected(_) => (false, "rejected"),
        _ => (false, "not taken"),
    };
    feedback(server, feedback_base, deployment.action.as_str(), success, detail)?;
    Ok(Probe {
        outcome,
        sleep: base.sleep,
    })
}

fn feedback(server: Server<'_>, deployment_path: &str, action: &str, success: bool, detail: &str) -> Result<(), Error> {
    let mut path = [0u8; ddi::TEXT + 16];
    let length = deployment_path.len();
    let end = length + "/feedback".len();
    let slot = path.get_mut(..end).ok_or(Error::BadName)?;
    slot[..length].copy_from_slice(deployment_path.as_bytes());
    slot[length..].copy_from_slice(b"/feedback");
    let path = core::str::from_utf8(slot).map_err(|_| Error::BadName)?;
    let mut body = [0u8; 256];
    let body = ddi::feedback(&mut body, action, success, detail)?;
    let mut answer = [0u8; 256];
    let response = http::request(
        server.address,
        "POST",
        server.host,
        path,
        body.as_bytes(),
        &mut answer,
        TIMEOUT,
    )?;
    if response.status != 200 {
        return Err(Error::Status(response.status));
    }
    Ok(())
}
