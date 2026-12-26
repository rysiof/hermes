//! MCUmgr's other groups, as Zephyr's: files (8), settings (3), statistics (2) and the shell (9). What they're
//! about is the kernel's, behind a trait each, so that this, the protocol and its checks, runs on the host.
//!
//! | Group, id | Request | Answer |
//! |---|---|---|
//! | 8, 0 file (write) | `{"name", "off", "data", "len" (with off 0)}` | `{"off"}` |
//! | 8, 0 file (read) | `{"name", "off"}` | `{"off", "data", "len" (with off 0)}` |
//! | 8, 1 status (read) | `{"name"}` | `{"len"}` |
//! | 8, 2 hash or checksum (read) | `{"name", "type"?, "off"?, "len"?}` | `{"type", "off", "len", "output"}` |
//! | 8, 3 supported types (read) | `{}` | `{"types": {"sha256": {...}, "crc32": {...}}}` |
//! | 8, 4 close (write) | `{}` | `{}` |
//! | 3, 0 setting (read) | `{"name", "max_size"?}` | `{"val", "max_size"?}`: the most there's room for, if that's less than was asked for |
//! | 3, 0 setting (write) | `{"name", "val"}` | `{}` |
//! | 3, 1 delete (write) | `{"name"}` | `{}` |
//! | 3, 2 commit (write) | `{}` | `{}` |
//! | 3, 3 load (read), save (write) | `{}` | `{}` |
//! | 2, 0 group (read) | `{"name"}` | `{"name", "fields": {name: value, ...}}` |
//! | 2, 1 list (read) | `{}` | `{"stat_list": [name, ...]}` |
//! | 9, 0 exec (write) | `{"argv": [...]}` | `{"o", "ret"}` |
//!
//! A file's name is a path, which has to be absolute and may not have an empty, `.` or `..` part in it: Zephyr
//! takes whatever the file system does, and leaves checking to a hook; here nothing outside the path asked for can
//! be named. An upload goes on from where it's got to; a piece for anywhere else gives the upload up, as Zephyr's
//! does, answered `MGMT_ERR_EUNKNOWN` with where it had got to as `len`; nothing may go past the `len` the first
//! piece gave. A download from past the end is refused.

use crate::cbor::{CborError, Decoder, Encoder, Item};
use crate::mgmt::Failure;
use crate::smp::{Header, Op, Rc, group};
use hermes_crypto::hash::Sha256;

/// The longest path: Zephyr's `MCUMGR_GRP_FS_PATH_LEN`'s default.
pub const PATH_LEN: usize = 64;
/// The longest setting's name.
pub const NAME_LEN: usize = 64;
/// The most arguments a shell command is given.
pub const MAX_ARGV: usize = 16;

/// A file system, as the file group sees it.
pub trait Files {
    /// How long the file is.
    fn size(&mut self, path: &str) -> Result<usize, Rc>;
    /// Reads from `offset`, saying how much.
    fn read(&mut self, path: &str, offset: usize, out: &mut [u8]) -> Result<usize, Rc>;
    /// Writes at `offset`; at 0 the file is started afresh, empty.
    fn write(&mut self, path: &str, offset: usize, data: &[u8]) -> Result<(), Rc>;
    /// Lets go of anything kept open between requests.
    fn close(&mut self) {}
}

/// Settings, by name.
pub trait Settings {
    fn get(&mut self, name: &str, out: &mut [u8]) -> Result<usize, Rc>;
    fn set(&mut self, name: &str, value: &[u8]) -> Result<(), Rc>;
    fn delete(&mut self, name: &str) -> Result<(), Rc>;
    fn commit(&mut self) -> Result<(), Rc>;
    fn load(&mut self) -> Result<(), Rc>;
    fn save(&mut self) -> Result<(), Rc>;
}

/// Statistics, in groups.
pub trait Stats {
    /// Each group's name, once.
    fn groups(&mut self, each: &mut dyn FnMut(&str));
    /// A group's fields and their values, or `NoEntry` if there's no such group.
    fn fields(&mut self, group: &str, each: &mut dyn FnMut(&str, u64)) -> Result<(), Rc>;
}

/// A shell to run a command in.
pub trait Shell {
    /// Runs `argv`, and gives what it printed, as much as was kept, and what it returned.
    fn exec(&mut self, argv: &[&str]) -> (&[u8], i32);
}

/// As much of `bytes` as is whole UTF-8 and fits in `room`: a cut that would split a character is made before it.
pub fn utf8_prefix(bytes: &[u8], room: usize) -> &str {
    let bytes = &bytes[..bytes.len().min(room)];
    match core::str::from_utf8(bytes) {
        Ok(text) => text,
        // What's before the first byte that isn't, which is valid by what the error says.
        Err(error) => core::str::from_utf8(&bytes[..error.valid_up_to()]).unwrap_or(""),
    }
}

/// Which groups are served, and what serves them.
pub struct Handlers<'a> {
    pub files: Option<&'a mut dyn Files>,
    pub settings: Option<&'a mut dyn Settings>,
    pub stats: Option<&'a mut dyn Stats>,
    pub shell: Option<&'a mut dyn Shell>,
}

/// Whether a request is for one of these groups at all.
pub const fn is_ours(group_id: u16) -> bool {
    matches!(group_id, group::FS | group::SETTINGS | group::STAT | group::SHELL)
}

/// Whether a file's name is one that may be used: absolute, and with no empty, `.` or `..` part.
pub fn path_allowed(path: &str) -> bool {
    path.len() <= PATH_LEN
        && path.len() > 1
        && path.starts_with('/')
        && path[1..]
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..")
        && !path.bytes().any(|b| b == 0 || b == b'\\')
}

struct Upload {
    path: [u8; PATH_LEN],
    path_len: usize,
    total: usize,
    written: usize,
}

impl Upload {
    fn path(&self) -> &str {
        core::str::from_utf8(&self.path[..self.path_len]).unwrap_or("")
    }
}

/// What lasts between requests: an upload under way.
pub struct State {
    upload: Option<Upload>,
}

impl State {
    pub const fn new() -> Self {
        Self { upload: None }
    }

    /// Answers a request for one of these groups, writing the body of its answer.
    pub fn dispatch(
        &mut self,
        handlers: &mut Handlers<'_>,
        header: &Header,
        payload: &[u8],
        out: &mut Encoder,
    ) -> Result<(), Failure> {
        let write = header.op == Op::Write;
        match header.group {
            group::FS => {
                let files = handlers.files.as_deref_mut().ok_or(Rc::NotSupported)?;
                let result = match (header.id, write) {
                    (0, true) => self.upload(files, payload, out),
                    (0, false) => download(files, payload, out),
                    (1, false) => status(files, payload, out),
                    (2, false) => hash(files, payload, out),
                    (3, false) => supported(out),
                    (4, true) => {
                        self.upload = None;
                        out.map(0).map(|_| ()).map_err(Failure::from)
                    }
                    _ => Err(Rc::NotSupported.into()),
                };
                // Only an upload under way keeps its file open, so that the device's own code can have any other.
                if self.upload.is_none() {
                    files.close();
                }
                result
            }
            group::SETTINGS => {
                let settings = handlers.settings.as_deref_mut().ok_or(Rc::NotSupported)?;
                settings_request(settings, header.id, write, payload, out)
            }
            group::STAT => {
                let stats = handlers.stats.as_deref_mut().ok_or(Rc::NotSupported)?;
                match (header.id, write) {
                    (0, false) => stat_group(stats, payload, out),
                    (1, false) => stat_list(stats, out),
                    _ => Err(Rc::NotSupported.into()),
                }
            }
            group::SHELL => {
                let shell = handlers.shell.as_deref_mut().ok_or(Rc::NotSupported)?;
                match (header.id, write) {
                    (0, true) => exec(shell, payload, out),
                    _ => Err(Rc::NotSupported.into()),
                }
            }
            _ => Err(Rc::NotSupported.into()),
        }
    }

    fn upload(&mut self, files: &mut dyn Files, payload: &[u8], out: &mut Encoder) -> Result<(), Failure> {
        let (mut name, mut offset, mut data, mut length) = (None, None, None, None);
        Decoder::new(payload).map(|key, decoder| {
            match key {
                "name" => name = Some(decoder.read_text()?),
                "off" => offset = Some(decoder.read_unsigned()?),
                "data" => data = Some(decoder.read_bytes()?),
                "len" => length = Some(decoder.read_unsigned()?),
                _ => return Ok(false),
            }
            Ok(true)
        })?;
        let (Some(name), Some(offset), Some(data)) = (name, offset, data) else {
            return Err(Rc::Invalid.into());
        };
        if !path_allowed(name) {
            return Err(Rc::Invalid.into());
        }
        let offset = usize::try_from(offset).map_err(|_| Rc::Invalid)?;
        if offset == 0 {
            let total = usize::try_from(length.ok_or(Rc::Invalid)?).map_err(|_| Rc::Invalid)?;
            let mut path = [0; PATH_LEN];
            path[..name.len()].copy_from_slice(name.as_bytes());
            self.upload = Some(Upload {
                path,
                path_len: name.len(),
                total,
                written: 0,
            });
        }
        let (total, mut written) = match &self.upload {
            Some(upload) if upload.path() == name => (upload.total, upload.written),
            _ => return Err(Rc::BadState.into()),
        };
        // Not where it's got to: as Zephyr's fs_mgmt does, the upload is given up, and the answer is
        // FS_MGMT_ERR_FILE_OFFSET_NOT_VALID, which SMP version 1 says as MGMT_ERR_EUNKNOWN, with where it had got to
        // as `len`, for the client to start again knowing that.
        if offset != written {
            self.upload = None;
            out.map(2)?
                .text("rc")?
                .unsigned(Rc::Unknown as u64)?
                .text("len")?
                .unsigned(written as u64)?;
            return Ok(());
        }
        if data.len() > total - written {
            self.upload = None;
            return Err(Rc::Invalid.into());
        }
        // The first piece makes the file, even an empty one.
        if (offset == 0 || !data.is_empty())
            && let Err(rc) = files.write(name, offset, data)
        {
            self.upload = None;
            return Err(rc.into());
        }
        written += data.len();
        if let Some(upload) = self.upload.as_mut() {
            upload.written = written;
        }
        if written == total {
            self.upload = None;
        }
        out.map(1)?.text("off")?.unsigned(written as u64)?;
        Ok(())
    }
}

impl Default for State {
    fn default() -> Self {
        Self::new()
    }
}

/// The name in a request, which has to be an allowed path.
fn read_name_and<'p>(
    payload: &'p [u8],
    mut other: impl FnMut(&str, &mut Decoder<'p>) -> Result<bool, CborError>,
) -> Result<&'p str, Failure> {
    let mut name = None;
    Decoder::new(payload).map(|key, decoder| {
        if key == "name" {
            name = Some(decoder.read_text()?);
            return Ok(true);
        }
        other(key, decoder)
    })?;
    let name = name.ok_or(Rc::Invalid)?;
    if !path_allowed(name) {
        return Err(Rc::Invalid.into());
    }
    Ok(name)
}

fn download(files: &mut dyn Files, payload: &[u8], out: &mut Encoder) -> Result<(), Failure> {
    let mut offset = None;
    let name = read_name_and(payload, |key, decoder| {
        if key == "off" {
            offset = Some(decoder.read_unsigned()?);
            return Ok(true);
        }
        Ok(false)
    })?;
    let offset = usize::try_from(offset.ok_or(Rc::Invalid)?).map_err(|_| Rc::Invalid)?;
    let size = files.size(name)?;
    if offset > size {
        return Err(Rc::Invalid.into());
    }
    // As much as the answer has room for, with its map and keys: 32 bytes is plenty for those.
    let mut chunk = [0u8; 512];
    let room = out.room().saturating_sub(32).min(chunk.len());
    let wanted = size.saturating_sub(offset).min(room);
    let got = files.read(name, offset, &mut chunk[..wanted])?;
    let pairs = if offset == 0 { 3 } else { 2 };
    out.map(pairs)?
        .text("off")?
        .unsigned(offset as u64)?
        .text("data")?
        .bytes(&chunk[..got])?;
    if offset == 0 {
        out.text("len")?.unsigned(size as u64)?;
    }
    Ok(())
}

fn status(files: &mut dyn Files, payload: &[u8], out: &mut Encoder) -> Result<(), Failure> {
    let name = read_name_and(payload, |_, _| Ok(false))?;
    let size = files.size(name)?;
    out.map(1)?.text("len")?.unsigned(size as u64)?;
    Ok(())
}

fn hash(files: &mut dyn Files, payload: &[u8], out: &mut Encoder) -> Result<(), Failure> {
    let (mut kind, mut offset, mut length) = (None, 0u64, None);
    let name = read_name_and(payload, |key, decoder| {
        match key {
            "type" => kind = Some(decoder.read_text()?),
            "off" => offset = decoder.read_unsigned()?,
            "len" => length = Some(decoder.read_unsigned()?),
            _ => return Ok(false),
        }
        Ok(true)
    })?;
    // Zephyr's default.
    let kind = kind.unwrap_or("crc32");
    let size = files.size(name)?;
    let offset = usize::try_from(offset).map_err(|_| Rc::Invalid)?;
    if offset > size {
        return Err(Rc::Invalid.into());
    }
    let length = match length {
        Some(length) => usize::try_from(length)
            .map_err(|_| Rc::Invalid)?
            .min(size.saturating_sub(offset)),
        None => size.saturating_sub(offset),
    };
    let mut sha = Sha256::new();
    let mut crc = 0u32;
    let mut at = offset;
    let mut chunk = [0u8; 256];
    while at < offset + length {
        let want = (offset + length - at).min(chunk.len());
        let got = files.read(name, at, &mut chunk[..want])?;
        if got == 0 {
            return Err(Rc::Unknown.into());
        }
        match kind {
            "sha256" => sha.update(&chunk[..got]),
            "crc32" => crc = hermes_kcore::crc::crc32_ieee_update(crc, &chunk[..got]),
            _ => return Err(Rc::NotSupported.into()),
        }
        at += got;
    }
    out.map(4)?
        .text("type")?
        .text(kind)?
        .text("off")?
        .unsigned(offset as u64)?
        .text("len")?
        .unsigned(length as u64)?
        .text("output")?;
    match kind {
        "sha256" => out.bytes(&sha.finish())?,
        "crc32" => out.unsigned(u64::from(crc))?,
        _ => return Err(Rc::NotSupported.into()),
    };
    Ok(())
}

fn supported(out: &mut Encoder) -> Result<(), Failure> {
    out.map(1)?.text("types")?.map(2)?;
    out.text("sha256")?
        .map(2)?
        .text("format")?
        .unsigned(1)?
        .text("size")?
        .unsigned(32)?;
    out.text("crc32")?
        .map(2)?
        .text("format")?
        .unsigned(0)?
        .text("size")?
        .unsigned(4)?;
    Ok(())
}

fn setting_name<'p>(
    payload: &'p [u8],
    mut other: impl FnMut(&str, &mut Decoder<'p>) -> Result<bool, CborError>,
) -> Result<&'p str, Failure> {
    let mut name = None;
    Decoder::new(payload).map(|key, decoder| {
        if key == "name" {
            name = Some(decoder.read_text()?);
            return Ok(true);
        }
        other(key, decoder)
    })?;
    let name = name.ok_or(Rc::Invalid)?;
    if name.is_empty() || name.len() > NAME_LEN {
        return Err(Rc::Invalid.into());
    }
    Ok(name)
}

fn settings_request(
    settings: &mut dyn Settings,
    id: u8,
    write: bool,
    payload: &[u8],
    out: &mut Encoder,
) -> Result<(), Failure> {
    match (id, write) {
        (0, false) => {
            let mut max = None;
            let name = setting_name(payload, |key, decoder| {
                if key == "max_size" {
                    max = Some(decoder.read_unsigned()?);
                    return Ok(true);
                }
                Ok(false)
            })?;
            let mut value = [0u8; 256];
            // Beside the value there's a map, "val", "max_size" and two lengths: 20 bytes.
            let room = out.room().saturating_sub(20).min(value.len());
            let limited = max.is_some_and(|max| max > room as u64);
            let limit = max.map_or(room, |max| max.min(room as u64) as usize);
            let length = settings.get(name, &mut value[..limit])?;
            out.map(1 + usize::from(limited))?
                .text("val")?
                .bytes(&value[..length])?;
            if limited {
                out.text("max_size")?.unsigned(room as u64)?;
            }
            Ok(())
        }
        (0, true) => {
            let mut value = None;
            let name = setting_name(payload, |key, decoder| {
                if key == "val" {
                    value = Some(decoder.read_bytes()?);
                    return Ok(true);
                }
                Ok(false)
            })?;
            settings.set(name, value.ok_or(Rc::Invalid)?)?;
            out.map(0)?;
            Ok(())
        }
        (1, true) => {
            let name = setting_name(payload, |_, _| Ok(false))?;
            settings.delete(name)?;
            out.map(0)?;
            Ok(())
        }
        (2, true) => {
            settings.commit()?;
            out.map(0)?;
            Ok(())
        }
        (3, false) => {
            settings.load()?;
            out.map(0)?;
            Ok(())
        }
        (3, true) => {
            settings.save()?;
            out.map(0)?;
            Ok(())
        }
        _ => Err(Rc::NotSupported.into()),
    }
}

fn stat_group(stats: &mut dyn Stats, payload: &[u8], out: &mut Encoder) -> Result<(), Failure> {
    let mut name = None;
    Decoder::new(payload).map(|key, decoder| {
        if key == "name" {
            name = Some(decoder.read_text()?);
            return Ok(true);
        }
        Ok(false)
    })?;
    let name = name.ok_or(Rc::Invalid)?;
    let mut count = 0;
    stats.fields(name, &mut |_, _| count += 1)?;
    out.map(2)?.text("name")?.text(name)?.text("fields")?.map(count)?;
    let mut error = None;
    stats.fields(name, &mut |field, value| {
        if error.is_none() {
            error = out.text(field).and_then(|e| e.unsigned(value)).err();
        }
    })?;
    match error {
        Some(error) => Err(error.into()),
        None => Ok(()),
    }
}

fn stat_list(stats: &mut dyn Stats, out: &mut Encoder) -> Result<(), Failure> {
    let mut count = 0;
    stats.groups(&mut |_| count += 1);
    out.map(1)?.text("stat_list")?.array(count)?;
    let mut error = None;
    stats.groups(&mut |name| {
        if error.is_none() {
            error = out.text(name).err();
        }
    });
    match error {
        Some(error) => Err(error.into()),
        None => Ok(()),
    }
}

fn exec(shell: &mut dyn Shell, payload: &[u8], out: &mut Encoder) -> Result<(), Failure> {
    let mut argv = [""; MAX_ARGV];
    let mut count = None;
    Decoder::new(payload).map(|key, decoder| {
        if key != "argv" {
            return Ok(false);
        }
        let Item::Array(Some(length)) = decoder.item()? else {
            return Err(CborError::Unexpected);
        };
        let length = usize::try_from(length).map_err(|_| CborError::Unexpected)?;
        if length == 0 || length > MAX_ARGV {
            return Err(CborError::Unexpected);
        }
        for arg in argv.iter_mut().take(length) {
            *arg = decoder.read_text()?;
        }
        count = Some(length);
        Ok(true)
    })?;
    let count = count.ok_or(Rc::Invalid)?;
    // The answer's map, its keys, `ret` and the text's own head take less than 24 bytes.
    let room = out.room().saturating_sub(24);
    let (output, ret) = shell.exec(&argv[..count]);
    let text = utf8_prefix(output, room);
    out.map(2)?.text("o")?.text(text)?.text("ret")?.int(i64::from(ret))?;
    Ok(())
}

#[cfg(test)]
#[path = "groups_tests.rs"]
mod tests;
