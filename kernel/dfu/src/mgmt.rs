//! MCUmgr's handlers: what an SMP request does to the slots and what's said back, whatever it came over.
//! The image group (1) lists images, uploads one to the secondary slot, marks it for a test or for good,
//! confirms the running one and erases the secondary; the OS group (0) echoes, resets, and says how big a
//! request can be. Commands and their maps are Zephyr's, from its MCUmgr documentation:
//!
//! | Group, id | Request | Answer |
//! |---|---|---|
//! | 0, 0 echo (write) | `{"d": text}` | `{"r": text}` |
//! | 0, 5 reset (write) | `{}` | `{}`, then the reset |
//! | 0, 6 parameters (read) | `{}` | `{"buf_size", "buf_count"}` |
//! | 1, 0 state (read) | `{}` | `{"images": [{"slot", "version", "hash", "bootable", "pending", "confirmed", "active", "permanent"}], "splitStatus": 0}` |
//! | 1, 0 state (write) | `{"hash"?, "confirm"?}` | as for a read |
//! | 1, 1 upload (write) | `{"off", "data", "len" (first), "sha"? (first), "image"? (0)}` | `{"rc": 0, "off"}` |
//! | 1, 5 erase (write) | `{}` | `{}` |
//!
//! An error is `{"rc": n}`, with Zephyr's `MGMT_ERR_*` numbers, under either version of SMP.

use crate::cbor::{CborError, Decoder, Encoder};
use crate::image::{self, ImageError};
use crate::smp::{self, Header, Op, Rc};
use crate::stream_flash::StreamFlash;
use crate::trailer::{self, Flag, Magic, SwapType};
use hermes_crypto::hash::Sha256;
use hermes_kcore::storage::{Flash, StorageError};

/// The two slots an application sees.
pub struct Pair<P: Flash, S: Flash> {
    pub primary: P,
    pub secondary: S,
}

/// What the transport should do once the answer's gone.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Action {
    None,
    Reset,
}

/// Which groups are served.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Groups {
    pub os: bool,
    pub image: bool,
}

const STREAM_BUFFER: usize = 512;

struct Upload {
    stream: StreamFlash<STREAM_BUFFER>,
    length: usize,
    sha: Option<[u8; 32]>,
    hash: Sha256,
}

/// One slot's line in the image list.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct SlotState {
    pub slot: u8,
    pub version: image::Version,
    pub hash: [u8; 32],
    pub bootable: bool,
    pub pending: bool,
    pub confirmed: bool,
    pub active: bool,
    pub permanent: bool,
}

/// The server's state between requests: an upload under way, if there is one.
pub struct Server {
    groups: Groups,
    /// What a request may be, for the parameters command: the transport's buffer.
    buffer_size: usize,
    upload: Option<Upload>,
}

/// Why a request failed: what goes in its answer's `rc`.
pub enum Failure {
    Rc(Rc),
}

impl From<CborError> for Failure {
    fn from(error: CborError) -> Self {
        Failure::Rc(match error {
            CborError::Full => Rc::NoMemory,
            _ => Rc::Invalid,
        })
    }
}

impl From<StorageError> for Failure {
    fn from(_: StorageError) -> Self {
        Failure::Rc(Rc::Unknown)
    }
}

impl From<Rc> for Failure {
    fn from(rc: Rc) -> Self {
        Failure::Rc(rc)
    }
}

/// Room an image may take in a slot: all but the trailer's sector.
pub fn capacity<F: Flash>(slot: &F) -> usize {
    let geometry = slot.geometry();
    geometry.size - geometry.erase_size
}

fn header_and_hash<F: Flash>(slot: &mut F) -> Result<(image::Header, [u8; 32]), ImageError> {
    let capacity = capacity(slot);
    Ok((image::read_header(slot)?, image::stated_hash(slot, capacity)?))
}

/// The images there are, as `img_mgmt`'s state read says them.
pub fn slot_states<P: Flash, S: Flash>(pair: &mut Pair<P, S>) -> Result<[Option<SlotState>; 2], StorageError> {
    let primary_trailer = trailer::read(&mut pair.primary)?;
    let secondary_trailer = trailer::read(&mut pair.secondary)?;
    let swap = trailer::swap_type(&primary_trailer, &secondary_trailer);
    let mut out = [None, None];
    for (slot, state) in out.iter_mut().enumerate() {
        let found = if slot == 0 {
            header_and_hash(&mut pair.primary)
        } else {
            header_and_hash(&mut pair.secondary)
        };
        let Ok((header, hash)) = found else { continue };
        let (pending, permanent, confirmed) = if slot == 0 {
            (false, false, trailer::is_confirmed(&primary_trailer))
        } else {
            match swap {
                SwapType::Test => (true, false, false),
                SwapType::Perm => (true, true, false),
                // It's what the next boot goes back to.
                SwapType::Revert => (false, false, true),
                SwapType::None => (false, false, false),
            }
        };
        *state = Some(SlotState {
            slot: slot as u8,
            version: header.version,
            hash,
            bootable: header.flags & image::flags::NON_BOOTABLE == 0,
            pending,
            confirmed,
            active: slot == 0,
            permanent,
        });
    }
    Ok(out)
}

/// Asks for the secondary's image at the next boot, once or for good, as Zephyr's `boot_request_upgrade`.
/// Its hash is checked first, so as not to ask for something that's arrived damaged.
pub fn request_upgrade<P: Flash, S: Flash>(pair: &mut Pair<P, S>, permanent: bool) -> Result<(), Rc> {
    let capacity = capacity(&pair.secondary);
    image::check_hash(&mut pair.secondary, capacity).map_err(|_| Rc::Corrupt)?;
    let state = trailer::read(&mut pair.secondary).map_err(|_| Rc::Unknown)?;
    match state.magic {
        Magic::Unset => trailer::write_magic(&mut pair.secondary).map_err(|_| Rc::Unknown)?,
        Magic::Good => {}
        // Only an erase would get it back, and that's an upload's to do.
        Magic::Bad => return Err(Rc::BadState),
    }
    if permanent {
        match state.image_ok {
            Flag::Unset => trailer::write_image_ok(&mut pair.secondary).map_err(|_| Rc::Unknown)?,
            Flag::Set => {}
            Flag::Bad => return Err(Rc::BadState),
        }
    }
    Ok(())
}

/// Says the running image is good, so that it stays, as Zephyr's `boot_write_img_confirmed`. Nothing to do if
/// it's confirmed already, or was never on trial.
pub fn confirm<P: Flash, S: Flash>(pair: &mut Pair<P, S>) -> Result<(), Rc> {
    let state = trailer::read(&mut pair.primary).map_err(|_| Rc::Unknown)?;
    if state.magic != Magic::Good {
        return Ok(());
    }
    match state.image_ok {
        Flag::Unset => trailer::write_image_ok(&mut pair.primary).map_err(|_| Rc::Unknown),
        Flag::Set => Ok(()),
        Flag::Bad => Err(Rc::BadState),
    }
}

impl Server {
    pub const fn new(groups: Groups, buffer_size: usize) -> Self {
        Self {
            groups,
            buffer_size,
            upload: None,
        }
    }

    /// Answers one request, into `response`, returning its length and what to do once it's sent.
    pub fn handle<P: Flash, S: Flash>(
        &mut self,
        pair: &mut Pair<P, S>,
        request: &[u8],
        response: &mut [u8],
    ) -> (usize, Action) {
        answer(request, response, |header, payload, out, action| {
            self.dispatch(pair, header, payload, out, action)
        })
    }

    /// As [`Server::handle`], with no slots: the OS group alone, for an image with no image group.
    pub fn handle_os(&mut self, request: &[u8], response: &mut [u8]) -> (usize, Action) {
        answer(request, response, |header, payload, out, action| {
            self.dispatch_os(header, payload, out, action)
        })
    }

    fn dispatch_os(
        &mut self,
        header: &Header,
        payload: &[u8],
        out: &mut Encoder,
        action: &mut Action,
    ) -> Result<(), Failure> {
        let write = header.op == Op::Write;
        match (header.group, header.id, write) {
            (smp::group::OS, 0, _) if self.groups.os => {
                let mut text = None;
                Decoder::new(payload).map(|key, decoder| {
                    if key == "d" {
                        text = Some(decoder.read_text()?);
                        return Ok(true);
                    }
                    Ok(false)
                })?;
                out.map(1)?.text("r")?.text(text.ok_or(Rc::Invalid)?)?;
                Ok(())
            }
            (smp::group::OS, 5, true) if self.groups.os => {
                out.map(0)?;
                *action = Action::Reset;
                Ok(())
            }
            (smp::group::OS, 6, false) if self.groups.os => {
                out.map(2)?
                    .text("buf_size")?
                    .unsigned(self.buffer_size as u64)?
                    .text("buf_count")?
                    .unsigned(1)?;
                Ok(())
            }
            _ => Err(Rc::NotSupported.into()),
        }
    }

    fn dispatch<P: Flash, S: Flash>(
        &mut self,
        pair: &mut Pair<P, S>,
        header: &Header,
        payload: &[u8],
        out: &mut Encoder,
        action: &mut Action,
    ) -> Result<(), Failure> {
        let write = header.op == Op::Write;
        if header.group == smp::group::OS {
            return self.dispatch_os(header, payload, out, action);
        }
        match (header.group, header.id, write) {
            (smp::group::IMAGE, 0, false) if self.groups.image => self.state(pair, out),
            (smp::group::IMAGE, 0, true) if self.groups.image => {
                self.set_state(pair, payload)?;
                self.state(pair, out)
            }
            (smp::group::IMAGE, 1, true) if self.groups.image => self.upload(pair, payload, out),
            (smp::group::IMAGE, 5, true) if self.groups.image => {
                if trailer::swap_type(&trailer::read(&mut pair.primary)?, &trailer::read(&mut pair.secondary)?)
                    == SwapType::Revert
                {
                    return Err(Rc::BadState.into());
                }
                self.upload = None;
                let geometry = pair.secondary.geometry();
                pair.secondary.erase(0, geometry.size)?;
                out.map(0)?;
                Ok(())
            }
            _ => Err(Rc::NotSupported.into()),
        }
    }

    fn state<P: Flash, S: Flash>(&mut self, pair: &mut Pair<P, S>, out: &mut Encoder) -> Result<(), Failure> {
        let states = slot_states(pair)?;
        let count = states.iter().flatten().count();
        out.map(2)?.text("images")?.array(count)?;
        for state in states.iter().flatten() {
            let mut version = VersionText::default();
            core::fmt::write(&mut version, format_args!("{}", state.version)).map_err(|_| Rc::NoMemory)?;
            out.map(8)?
                .text("slot")?
                .unsigned(u64::from(state.slot))?
                .text("version")?
                .text(version.as_str())?
                .text("hash")?
                .bytes(&state.hash)?
                .text("bootable")?
                .bool(state.bootable)?
                .text("pending")?
                .bool(state.pending)?
                .text("confirmed")?
                .bool(state.confirmed)?
                .text("active")?
                .bool(state.active)?
                .text("permanent")?
                .bool(state.permanent)?;
        }
        out.text("splitStatus")?.unsigned(0)?;
        Ok(())
    }

    fn set_state<P: Flash, S: Flash>(&mut self, pair: &mut Pair<P, S>, payload: &[u8]) -> Result<(), Failure> {
        let mut hash = None;
        let mut confirm_it = false;
        Decoder::new(payload).map(|key, decoder| match key {
            "hash" => {
                hash = Some(decoder.read_bytes()?);
                Ok(true)
            }
            "confirm" => {
                confirm_it = decoder.read_bool()?;
                Ok(true)
            }
            _ => Ok(false),
        })?;
        let Some(hash) = hash else {
            return if confirm_it {
                Ok(confirm(pair)?)
            } else {
                Err(Rc::Invalid.into())
            };
        };
        let states = slot_states(pair)?;
        match states.iter().flatten().find(|state| state.hash[..] == *hash) {
            None => Err(Rc::NoEntry.into()),
            Some(state) if state.slot == 0 => {
                if confirm_it {
                    Ok(confirm(pair)?)
                } else {
                    // Testing what's already running means nothing.
                    Err(Rc::BadState.into())
                }
            }
            Some(_) => Ok(request_upgrade(pair, confirm_it)?),
        }
    }

    fn upload<P: Flash, S: Flash>(
        &mut self,
        pair: &mut Pair<P, S>,
        payload: &[u8],
        out: &mut Encoder,
    ) -> Result<(), Failure> {
        let mut offset = None;
        let mut data = None;
        let mut length = None;
        let mut sha = None;
        let mut image_number = 0;
        Decoder::new(payload).map(|key, decoder| {
            match key {
                "off" => offset = Some(decoder.read_unsigned()? as usize),
                "data" => data = Some(decoder.read_bytes()?),
                "len" => length = Some(decoder.read_unsigned()? as usize),
                "sha" => sha = Some(decoder.read_bytes()?),
                "image" => image_number = decoder.read_unsigned()?,
                _ => return Ok(false),
            }
            Ok(true)
        })?;
        let (Some(offset), Some(data)) = (offset, data) else {
            return Err(Rc::Invalid.into());
        };
        if image_number != 0 {
            return Err(Rc::Invalid.into());
        }
        if offset == 0 {
            // The secondary holds what the next boot goes back to, which isn't to be written over.
            if trailer::swap_type(&trailer::read(&mut pair.primary)?, &trailer::read(&mut pair.secondary)?)
                == SwapType::Revert
            {
                return Err(Rc::BadState.into());
            }
            let length = length.ok_or(Rc::Invalid)?;
            let capacity = capacity(&pair.secondary);
            if length == 0 || length > capacity {
                return Err(Rc::Invalid.into());
            }
            if data.len() < 4 || u32::from_le_bytes([data[0], data[1], data[2], data[3]]) != image::IMAGE_MAGIC {
                return Err(Rc::Invalid.into());
            }
            let sha = match sha {
                Some(sha) => Some(<[u8; 32]>::try_from(sha).map_err(|_| Rc::Invalid)?),
                None => None,
            };
            self.upload = None;
            // No request left from before.
            let geometry = pair.secondary.geometry();
            pair.secondary
                .erase(geometry.size - geometry.erase_size, geometry.erase_size)?;
            let stream = StreamFlash::new(&pair.secondary, capacity)?;
            self.upload = Some(Upload {
                stream,
                length,
                sha,
                hash: Sha256::new(),
            });
        }
        let upload = self.upload.as_mut().ok_or(Rc::Invalid)?;
        // Not where it's got to: the client is told where that is, and carries on from there.
        if offset == upload.stream.written() {
            if offset + data.len() > upload.length {
                self.upload = None;
                return Err(Rc::Invalid.into());
            }
            upload.stream.write(&mut pair.secondary, data)?;
            upload.hash.update(data);
        }
        let written = upload.stream.written();
        if written == upload.length {
            let upload = self.upload.take().expect("just used");
            let mut stream = upload.stream;
            stream.flush(&mut pair.secondary)?;
            let matched = upload.sha.is_none_or(|sha| sha == upload.hash.finish());
            let capacity = capacity(&pair.secondary);
            let checked = image::check_hash(&mut pair.secondary, capacity);
            if !matched || checked.is_err() {
                // So that it's not listed, or asked for.
                let erase = pair.secondary.geometry().erase_size;
                pair.secondary.erase(0, erase)?;
                return Err(Rc::Corrupt.into());
            }
        }
        out.map(2)?
            .text("rc")?
            .unsigned(0)?
            .text("off")?
            .unsigned(written as u64)?;
        Ok(())
    }
}

/// Answers one request into `response`, returning its length and what to do once it's sent: the header's
/// checked, `dispatch` writes the body of a read or a write, and a failure is answered `{"rc": n}` instead.
/// An answer of nothing means the packet wasn't a request, or `response` has no room for any answer.
pub fn answer(
    request: &[u8],
    response: &mut [u8],
    dispatch: impl FnOnce(&Header, &[u8], &mut Encoder, &mut Action) -> Result<(), Failure>,
) -> (usize, Action) {
    let Some(header) = Header::parse(request) else {
        return (0, Action::None);
    };
    let payload = request
        .get(smp::HEADER_LEN..smp::HEADER_LEN + header.length as usize)
        .unwrap_or(&[]);
    let reply_op = match header.op {
        Op::Read => Op::ReadResponse,
        Op::Write => Op::WriteResponse,
        // Answers aren't answered.
        _ => return (0, Action::None),
    };
    if response.len() < smp::HEADER_LEN + 8 {
        return (0, Action::None);
    }
    let (head, body) = response.split_at_mut(smp::HEADER_LEN);
    let mut action = Action::None;
    let length = {
        let mut encoder = Encoder::new(body);
        let result = if header.length as usize > payload.len() {
            Err(Failure::Rc(Rc::Invalid))
        } else {
            dispatch(&header, payload, &mut encoder, &mut action)
        };
        match result {
            Ok(()) => encoder.len(),
            Err(Failure::Rc(rc)) => {
                action = Action::None;
                let mut encoder = Encoder::new(body);
                let _ = encoder
                    .map(1)
                    .and_then(|e| e.text("rc"))
                    .and_then(|e| e.unsigned(rc as u64));
                encoder.len()
            }
        }
    };
    let reply = Header {
        op: reply_op,
        length: length as u16,
        ..header
    };
    head.copy_from_slice(&reply.to_bytes());
    (smp::HEADER_LEN + length, action)
}

/// Room for a version, as text.
#[derive(Default)]
struct VersionText {
    bytes: [u8; 32],
    length: usize,
}

impl VersionText {
    fn as_str(&self) -> &str {
        core::str::from_utf8(&self.bytes[..self.length]).unwrap_or("")
    }
}

impl core::fmt::Write for VersionText {
    fn write_str(&mut self, text: &str) -> core::fmt::Result {
        let end = self.length + text.len();
        if end > self.bytes.len() {
            return Err(core::fmt::Error);
        }
        self.bytes[self.length..end].copy_from_slice(text.as_bytes());
        self.length = end;
        Ok(())
    }
}

#[cfg(test)]
#[path = "mgmt_tests.rs"]
mod tests;
