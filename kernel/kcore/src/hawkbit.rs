//! Eclipse hawkBit's Direct Device Integration API, the part of it Zephyr's `subsys/mgmt/hawkbit` uses: the
//! controller's base resource, which says how long to sleep and whether there's a deployment; the deployment, with
//! its first chunk's first artifact, its size, SHA-256 and where to download it; and the feedback that closes an
//! action, with success or failure. All of it is JSON, read by `crate::json`.
//!
//! A link is followed by its path alone, against the server already in use: a server that names another host in a
//! link isn't followed there. An artifact is only good if it's the size and the SHA-256 its deployment says.

use crate::json::{Event, JsonError, Reader, Writer};
use core::fmt::Write as _;

/// The longest link or file name kept.
pub const TEXT: usize = 192;

/// Why something from the server couldn't be used.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum HawkbitError {
    Json(JsonError),
    /// Something the resource has to say isn't there, or isn't what it should be.
    Missing,
    /// A link or a name longer than is kept.
    TooLong,
    /// The artifact isn't the size its deployment says.
    Size,
    /// The artifact's SHA-256 isn't the one its deployment says.
    Hash,
}

impl From<JsonError> for HawkbitError {
    fn from(error: JsonError) -> Self {
        Self::Json(error)
    }
}

/// A short text, kept.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Text {
    bytes: [u8; TEXT],
    len: usize,
}

impl Text {
    pub const EMPTY: Self = Self {
        bytes: [0; TEXT],
        len: 0,
    };

    pub fn as_str(&self) -> &str {
        core::str::from_utf8(&self.bytes[..self.len]).unwrap_or("")
    }

    fn set(&mut self, value: crate::json::JsonStr<'_>) -> Result<(), HawkbitError> {
        let text = value.unescape(&mut self.bytes).map_err(|_| HawkbitError::TooLong)?;
        self.len = text.len();
        Ok(())
    }
}

/// The path of a link, with its query: what follows `scheme://authority`, or all of it if it's a path already.
pub fn href_path(href: &str) -> Option<&str> {
    let path = match href.split_once("://") {
        Some((_, rest)) => &rest[rest.find('/')?..],
        None => href,
    };
    (path.starts_with('/') && !path.contains(['\r', '\n', ' '])).then_some(path)
}

/// `HH:MM:SS` in seconds.
fn sleep_seconds(text: &str) -> Option<u32> {
    let mut parts = text.split(':');
    let mut total = 0u32;
    for _ in 0..3 {
        let part: u32 = parts.next()?.parse().ok()?;
        total = total.checked_mul(60)?.checked_add(part)?;
    }
    parts.next().is_none().then_some(total)
}

/// Goes through a document, saying for each string or number the keys it's under, an array being `[]` and only its
/// first element given.
fn walk<'a>(
    text: &'a str,
    mut value: impl FnMut(&[&'a str], Event<'a>) -> Result<(), HawkbitError>,
) -> Result<(), HawkbitError> {
    const DEPTH: usize = 12;
    let mut reader = Reader::new(text);
    let mut path: [&str; DEPTH] = [""; DEPTH];
    // Per level: whether it's an array, and how many elements it's had.
    let mut arrays = [(false, 0usize); DEPTH];
    let mut depth = 0usize;
    let mut pending_key: Option<&'a str> = None;
    // An element of an array past its first is skipped whole.
    while let Some(event) = reader.next_event()? {
        let in_array = depth > 0 && arrays[depth - 1].0;
        if in_array && !matches!(event, Event::ArrayEnd) {
            arrays[depth - 1].1 += 1;
            if arrays[depth - 1].1 > 1 {
                reader.skip(event)?;
                continue;
            }
        }
        match event {
            Event::Key(key) => pending_key = Some(key.raw()),
            Event::ObjectStart | Event::ArrayStart => {
                if depth == DEPTH {
                    return Err(HawkbitError::Missing);
                }
                path[depth] = if in_array {
                    "[]"
                } else {
                    pending_key.take().unwrap_or("")
                };
                arrays[depth] = (event == Event::ArrayStart, 0);
                depth += 1;
            }
            Event::ObjectEnd | Event::ArrayEnd => depth = depth.saturating_sub(1),
            scalar => {
                let key = if in_array {
                    "[]"
                } else {
                    pending_key.take().unwrap_or("")
                };
                if depth < DEPTH {
                    path[depth] = key;
                    value(&path[1..=depth], scalar)?;
                }
            }
        }
    }
    Ok(())
}

/// What the controller's base resource says.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Base {
    /// How long to wait before asking again, if it said.
    pub sleep: Option<u32>,
    /// The deployment waiting, by its link's path, if there is one.
    pub deployment: Option<Text>,
    /// An action to cancel, by its link's path.
    pub cancel: Option<Text>,
}

/// Reads the controller's base resource, `GET /{tenant}/controller/v1/{controllerId}`.
pub fn parse_base(text: &str) -> Result<Base, HawkbitError> {
    let mut base = Base {
        sleep: None,
        deployment: None,
        cancel: None,
    };
    walk(text, |path, event| {
        let Event::Str(value) = event else { return Ok(()) };
        match path {
            ["config", "polling", "sleep"] => {
                let mut buffer = [0; 16];
                base.sleep = value.unescape(&mut buffer).ok().and_then(sleep_seconds);
            }
            ["_links", "deploymentBase", "href"] | ["_links", "cancelAction", "href"] => {
                let mut href = Text::EMPTY;
                href.set(value)?;
                let path_text = href_path(href.as_str()).ok_or(HawkbitError::Missing)?;
                let mut kept = Text::EMPTY;
                kept.bytes[..path_text.len()].copy_from_slice(path_text.as_bytes());
                kept.len = path_text.len();
                if path[1] == "deploymentBase" {
                    base.deployment = Some(kept);
                } else {
                    base.cancel = Some(kept);
                }
            }
            _ => {}
        }
        Ok(())
    })?;
    Ok(base)
}

/// The artifact a deployment brings: the first of its first chunk.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Deployment {
    /// The action's id, as the feedback has to give it back.
    pub action: Text,
    pub filename: Text,
    pub size: u64,
    pub sha256: [u8; 32],
    /// Where to download it, by its link's path.
    pub download: Text,
}

fn hex32(text: &str) -> Option<[u8; 32]> {
    if text.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(text.get(i * 2..i * 2 + 2)?, 16).ok()?;
    }
    Some(out)
}

/// Reads a deployment, `GET .../deploymentBase/{actionId}`.
pub fn parse_deployment(text: &str) -> Result<Deployment, HawkbitError> {
    let mut action = None;
    let mut filename = None;
    let mut size = None;
    let mut sha256 = None;
    let mut download = None;
    walk(text, |path, event| {
        match (path, event) {
            (["id"], Event::Str(value)) => {
                let mut kept = Text::EMPTY;
                kept.set(value)?;
                action = Some(kept);
            }
            (["deployment", "chunks", "[]", "artifacts", "[]", rest @ ..], event) => match (rest, event) {
                (["filename"], Event::Str(value)) => {
                    let mut kept = Text::EMPTY;
                    kept.set(value)?;
                    filename = Some(kept);
                }
                (["size"], Event::Number(number)) => size = Some(number.as_u64()?),
                (["hashes", "sha256"], Event::Str(value)) => {
                    let mut buffer = [0; 64];
                    sha256 = value.unescape(&mut buffer).ok().and_then(hex32);
                }
                (["_links", "download-http"] | ["_links", "download"], _) => {}
                (["_links", "download-http", "href"], Event::Str(value)) => {
                    let mut href = Text::EMPTY;
                    href.set(value)?;
                    let path_text = href_path(href.as_str()).ok_or(HawkbitError::Missing)?;
                    let mut kept = Text::EMPTY;
                    kept.bytes[..path_text.len()].copy_from_slice(path_text.as_bytes());
                    kept.len = path_text.len();
                    download = Some(kept);
                }
                _ => {}
            },
            _ => {}
        }
        Ok(())
    })?;
    Ok(Deployment {
        action: action.ok_or(HawkbitError::Missing)?,
        filename: filename.ok_or(HawkbitError::Missing)?,
        size: size.ok_or(HawkbitError::Missing)?,
        sha256: sha256.ok_or(HawkbitError::Missing)?,
        download: download.ok_or(HawkbitError::Missing)?,
    })
}

/// Whether what was downloaded is the artifact the deployment named, by its size and then its SHA-256, which the
/// caller has worked out.
pub fn check_artifact(deployment: &Deployment, length: usize, sha256: &[u8; 32]) -> Result<(), HawkbitError> {
    if length as u64 != deployment.size {
        return Err(HawkbitError::Size);
    }
    if *sha256 != deployment.sha256 {
        return Err(HawkbitError::Hash);
    }
    Ok(())
}

/// The path of the base resource.
pub fn base_path<'a>(out: &'a mut [u8], tenant: &str, controller: &str) -> Option<&'a str> {
    let mut text = crate::log::text::FixedText::<TEXT>::new();
    write!(text, "/{tenant}/controller/v1/{controller}").ok()?;
    let bytes = text.as_bytes();
    if bytes.len() >= TEXT || controller.contains(['/', '?', ' ']) || tenant.contains(['/', '?', ' ']) {
        return None;
    }
    let out = out.get_mut(..bytes.len())?;
    out.copy_from_slice(bytes);
    core::str::from_utf8(out).ok()
}

/// The feedback that closes an action, for `POST .../deploymentBase/{actionId}/feedback`.
pub fn feedback<'a>(out: &'a mut [u8], action: &str, success: bool, detail: &str) -> Result<&'a str, HawkbitError> {
    let mut json = Writer::new(out);
    json.begin_object()?;
    json.key("id")?;
    json.string(action)?;
    json.key("status")?;
    json.begin_object()?;
    json.key("execution")?;
    json.string("closed")?;
    json.key("result")?;
    json.begin_object()?;
    json.key("finished")?;
    json.string(if success { "success" } else { "failure" })?;
    json.end_object()?;
    json.key("details")?;
    json.begin_array()?;
    json.string(detail)?;
    json.end_array()?;
    json.end_object()?;
    json.end_object()?;
    Ok(json.finish()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: &str = r#"{"config":{"polling":{"sleep":"00:01:05"}},
        "_links":{"deploymentBase":{"href":"http://192.0.2.1:8080/DEFAULT/controller/v1/dev1/deploymentBase/3?c=-2129030598"},
                  "configData":{"href":"http://192.0.2.1:8080/DEFAULT/controller/v1/dev1/configData"}}}"#;

    const DEPLOYMENT: &str = r#"{"id":"3","deployment":{"download":"forced","update":"forced",
        "chunks":[{"part":"os","version":"1.1","name":"app",
            "artifacts":[{"filename":"app.bin","hashes":{"sha1":"aa","md5":"bb",
                "sha256":"0102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f20"},
                "size":6000,
                "_links":{"download-http":{"href":"http:\/\/192.0.2.1:8080\/DEFAULT\/controller\/v1\/dev1\/softwaremodules\/1\/artifacts\/app.bin"},
                          "md5sum-http":{"href":"http://192.0.2.1:8080/x.MD5SUM"}}},
              {"filename":"second.bin","hashes":{"sha256":"ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff"},"size":1,
                "_links":{"download-http":{"href":"http://other/second.bin"}}}]},
          {"part":"bApp","artifacts":[{"filename":"third.bin","size":2}]}]}}"#;

    #[test]
    fn the_base_resource_says_sleep_and_deployment() {
        let base = parse_base(BASE).unwrap();
        assert_eq!(base.sleep, Some(65));
        assert_eq!(
            base.deployment.unwrap().as_str(),
            "/DEFAULT/controller/v1/dev1/deploymentBase/3?c=-2129030598"
        );
        assert_eq!(base.cancel, None);
        let idle = parse_base(r#"{"config":{"polling":{"sleep":"12:00:00"}},"_links":{}}"#).unwrap();
        assert_eq!((idle.sleep, idle.deployment), (Some(43200), None));
    }

    #[test]
    fn a_deployment_gives_its_first_artifact() {
        let deployment = parse_deployment(DEPLOYMENT).unwrap();
        assert_eq!(deployment.action.as_str(), "3");
        assert_eq!(deployment.filename.as_str(), "app.bin");
        assert_eq!(deployment.size, 6000);
        assert_eq!(deployment.sha256[0], 1);
        assert_eq!(deployment.sha256[31], 0x20);
        assert_eq!(
            deployment.download.as_str(),
            "/DEFAULT/controller/v1/dev1/softwaremodules/1/artifacts/app.bin"
        );
    }

    #[test]
    fn what_is_missing_or_wrong_is_refused() {
        assert_eq!(
            parse_deployment(r#"{"id":"3","deployment":{"chunks":[]}}"#),
            Err(HawkbitError::Missing)
        );
        let short_hash = DEPLOYMENT.replace("1d1e1f20", "1d1e1f");
        assert_eq!(parse_deployment(&short_hash), Err(HawkbitError::Missing));
        assert!(matches!(parse_base("{"), Err(HawkbitError::Json(_))));
        assert_eq!(href_path("http://host"), None);
        assert_eq!(href_path("http://host/a b"), None);
        assert_eq!(href_path("/a?b=c"), Some("/a?b=c"));
    }

    #[test]
    fn an_artifact_has_its_size_and_hash() {
        let deployment = parse_deployment(DEPLOYMENT).unwrap();
        let good = deployment.sha256;
        assert_eq!(check_artifact(&deployment, 6000, &good), Ok(()));
        assert_eq!(check_artifact(&deployment, 5999, &good), Err(HawkbitError::Size));
        let mut bad = good;
        bad[7] ^= 1;
        assert_eq!(check_artifact(&deployment, 6000, &bad), Err(HawkbitError::Hash));
    }

    #[test]
    fn feedback_and_paths() {
        let mut out = [0; 256];
        assert_eq!(
            feedback(&mut out, "3", true, "installed").unwrap(),
            r#"{"id":"3","status":{"execution":"closed","result":{"finished":"success"},"details":["installed"]}}"#
        );
        let mut out = [0; 64];
        assert_eq!(
            base_path(&mut out, "DEFAULT", "dev1"),
            Some("/DEFAULT/controller/v1/dev1")
        );
        assert_eq!(base_path(&mut out, "DEFAULT", "a/b"), None);
    }
}
