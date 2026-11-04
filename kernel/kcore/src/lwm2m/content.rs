//! Values to and from the server's Content-Formats: OMA's TLV, SenML-JSON (RFC 8428, as LwM2M 1.1 Core
//! §7.4.5 uses it), plain text and opaque for one resource, and CoRE link format for Discover.

use super::objects::Objects;
use super::tlv::{self, Tag};
use super::{Error, FORMAT_OPAQUE, FORMAT_SENML_JSON, FORMAT_TEXT, FORMAT_TLV, Kind, Path, SliceWriter, Value};
use crate::json::{Event, Reader, Writer};
use core::fmt::Write as _;

const MAX_ITEMS: usize = 32;

fn collect<'s>(objects: &'s Objects, path: &Path) -> Result<([(Path, Value<'s>); MAX_ITEMS], usize), Error> {
    let mut items = [(Path::default(), Value::Integer(0)); MAX_ITEMS];
    let mut count = 0;
    objects.visit(path, &mut |p, v| {
        *items.get_mut(count).ok_or(Error::TooBig)? = (p, v);
        count += 1;
        Ok(())
    })?;
    Ok((items, count))
}

/// What the server asked for, read and written in `format`. Says how long it is.
pub fn encode(objects: &Objects, path: &Path, format: u16, out: &mut [u8]) -> Result<usize, Error> {
    let (items, count) = collect(objects, path)?;
    let items = &items[..count];
    match format {
        FORMAT_TEXT | FORMAT_OPAQUE => {
            // One resource's value, and only one.
            let single = path.resource.is_some()
                && (path.resource_instance.is_some() || !objects.resource(path).is_ok_and(|r| r.multiple));
            let [(_, value)] = items else {
                return Err(Error::NotAcceptable);
            };
            if !single {
                return Err(Error::NotAcceptable);
            }
            match (format, value) {
                (FORMAT_OPAQUE, Value::Opaque(bytes)) => copy(bytes, out),
                (FORMAT_OPAQUE, _) | (FORMAT_TEXT, Value::Opaque(_)) => Err(Error::NotAcceptable),
                _ => text(value, out),
            }
        }
        FORMAT_TLV => encode_tlv(path, items, out),
        FORMAT_SENML_JSON => encode_senml(items, out),
        _ => Err(Error::NotAcceptable),
    }
}

fn copy(bytes: &[u8], out: &mut [u8]) -> Result<usize, Error> {
    out.get_mut(..bytes.len()).ok_or(Error::TooBig)?.copy_from_slice(bytes);
    Ok(bytes.len())
}

fn text(value: &Value<'_>, out: &mut [u8]) -> Result<usize, Error> {
    let mut w = SliceWriter { out, at: 0 };
    match value {
        Value::Integer(n) | Value::Time(n) => write!(w, "{n}"),
        Value::Float(f) => write!(w, "{f}"),
        Value::Boolean(b) => write!(w, "{}", u8::from(*b)),
        Value::String(s) => return copy(s, w.out),
        Value::ObjLink(o, i) => write!(w, "{o}:{i}"),
        Value::Opaque(_) => return Err(Error::NotAcceptable),
    }
    .map_err(|_| Error::TooBig)?;
    Ok(w.at)
}

fn tlv_value<'b>(value: &Value<'_>, scratch: &'b mut [u8; 8]) -> &'b [u8] {
    match value {
        Value::Integer(n) | Value::Time(n) => tlv::integer(*n, scratch),
        Value::Float(f) => {
            *scratch = f.to_be_bytes();
            &scratch[..]
        }
        Value::Boolean(b) => {
            scratch[0] = u8::from(*b);
            &scratch[..1]
        }
        Value::ObjLink(o, i) => {
            scratch[..2].copy_from_slice(&o.to_be_bytes());
            scratch[2..4].copy_from_slice(&i.to_be_bytes());
            &scratch[..4]
        }
        // Strings and opaque are copied by the caller; nothing to convert.
        Value::String(_) | Value::Opaque(_) => &[],
    }
}

fn write_value_tlv(tag: Tag, id: u16, value: &Value<'_>, out: &mut [u8]) -> Result<usize, Error> {
    let mut scratch = [0; 8];
    let bytes = match value {
        Value::String(s) | Value::Opaque(s) => *s,
        other => tlv_value(other, &mut scratch),
    };
    tlv::write(tag, id, bytes, out).ok_or(Error::TooBig)
}

/// Resources of one instance, multiple ones as a Multiple Resource of their instances.
fn resources_tlv(items: &[(Path, Value<'_>)], out: &mut [u8]) -> Result<usize, Error> {
    let mut at = 0;
    let mut index = 0;
    while index < items.len() {
        let (path, value) = &items[index];
        let resource = path.resource.unwrap_or(0);
        if path.resource_instance.is_none() {
            at += write_value_tlv(Tag::Resource, resource, value, &mut out[at..])?;
            index += 1;
            continue;
        }
        let mut inner = [0; 256];
        let mut length = 0;
        while let Some((p, v)) = items.get(index).filter(|(p, _)| p.resource == Some(resource)) {
            length += write_value_tlv(
                Tag::ResourceInstance,
                p.resource_instance.unwrap_or(0),
                v,
                &mut inner[length..],
            )?;
            index += 1;
        }
        at += tlv::write(Tag::MultipleResource, resource, &inner[..length], &mut out[at..]).ok_or(Error::TooBig)?;
    }
    Ok(at)
}

fn encode_tlv(path: &Path, items: &[(Path, Value<'_>)], out: &mut [u8]) -> Result<usize, Error> {
    match path.depth() {
        1 => {
            let mut inner = [0; 1024];
            let length = resources_tlv(items, &mut inner)?;
            tlv::write(Tag::ObjectInstance, 0, &inner[..length], out).ok_or(Error::TooBig)
        }
        4 => {
            let [(p, v)] = items else { return Err(Error::NotFound) };
            write_value_tlv(Tag::ResourceInstance, p.resource_instance.unwrap_or(0), v, out)
        }
        _ => resources_tlv(items, out),
    }
}

fn path_text(path: &Path) -> Result<([u8; 32], usize), Error> {
    let mut buffer = [0; 32];
    let mut w = SliceWriter {
        out: &mut buffer,
        at: 0,
    };
    path.write(&mut w).map_err(|_| Error::TooBig)?;
    let length = w.at;
    Ok((buffer, length))
}

fn encode_senml(items: &[(Path, Value<'_>)], out: &mut [u8]) -> Result<usize, Error> {
    let too_big = |_| Error::TooBig;
    let mut w = Writer::new(out);
    w.begin_array().map_err(too_big)?;
    for (path, value) in items {
        let (name, length) = path_text(path)?;
        w.begin_object().map_err(too_big)?;
        w.key("n").map_err(too_big)?;
        w.string(core::str::from_utf8(&name[..length]).map_err(|_| Error::TooBig)?)
            .map_err(too_big)?;
        match value {
            Value::Integer(n) | Value::Time(n) => {
                w.key("v").map_err(too_big)?;
                w.int(*n).map_err(too_big)?;
            }
            Value::Float(f) => {
                w.key("v").map_err(too_big)?;
                w.float(*f).map_err(too_big)?;
            }
            Value::Boolean(b) => {
                w.key("vb").map_err(too_big)?;
                w.boolean(*b).map_err(too_big)?;
            }
            Value::String(s) => {
                w.key("vs").map_err(too_big)?;
                w.string(core::str::from_utf8(s).map_err(|_| Error::NotAcceptable)?)
                    .map_err(too_big)?;
            }
            Value::ObjLink(o, i) => {
                let mut buffer = [0; 12];
                let mut sw = SliceWriter {
                    out: &mut buffer,
                    at: 0,
                };
                write!(sw, "{o}:{i}").map_err(|_| Error::TooBig)?;
                let length = sw.at;
                w.key("vlo").map_err(too_big)?;
                w.string(core::str::from_utf8(&buffer[..length]).map_err(|_| Error::TooBig)?)
                    .map_err(too_big)?;
            }
            Value::Opaque(bytes) => {
                let mut buffer = [0; 96];
                let length = crate::base64::encode(bytes, &mut buffer).map_err(|_| Error::TooBig)?;
                // SenML's data values are base64url without padding, RFC 8428 §5.
                for byte in &mut buffer[..length] {
                    *byte = match *byte {
                        b'+' => b'-',
                        b'/' => b'_',
                        other => other,
                    };
                }
                let trimmed = buffer[..length].iter().rposition(|b| *b != b'=').map_or(0, |p| p + 1);
                w.key("vd").map_err(too_big)?;
                w.string(core::str::from_utf8(&buffer[..trimmed]).map_err(|_| Error::TooBig)?)
                    .map_err(too_big)?;
            }
        }
        w.end_object().map_err(too_big)?;
    }
    w.end_array().map_err(too_big)?;
    Ok(w.finish().map_err(too_big)?.len())
}

/// A value from bytes that say nothing of their type, by the resource's: TLV's and plain text's.
fn typed<'p>(kind: Kind, bytes: &'p [u8], text: bool) -> Result<Value<'p>, Error> {
    let as_text = || core::str::from_utf8(bytes).map_err(|_| Error::BadRequest);
    Ok(match kind {
        Kind::String => {
            as_text()?;
            Value::String(bytes)
        }
        Kind::Opaque => Value::Opaque(bytes),
        Kind::Integer | Kind::Time => {
            let n = if text {
                as_text()?.trim().parse().map_err(|_| Error::BadRequest)?
            } else {
                tlv::read_integer(bytes).ok_or(Error::BadRequest)?
            };
            if kind == Kind::Time {
                Value::Time(n)
            } else {
                Value::Integer(n)
            }
        }
        Kind::Float => Value::Float(if text {
            as_text()?.trim().parse().map_err(|_| Error::BadRequest)?
        } else {
            tlv::read_float(bytes).ok_or(Error::BadRequest)?
        }),
        Kind::Boolean => Value::Boolean(match bytes {
            [0] | b"0" => false,
            [1] | b"1" => true,
            _ => return Err(Error::BadRequest),
        }),
        Kind::ObjLink => {
            if text {
                let (o, i) = as_text()?.split_once(':').ok_or(Error::BadRequest)?;
                Value::ObjLink(
                    o.parse().map_err(|_| Error::BadRequest)?,
                    i.parse().map_err(|_| Error::BadRequest)?,
                )
            } else {
                let [a, b, c, d] = bytes else {
                    return Err(Error::BadRequest);
                };
                Value::ObjLink(u16::from_be_bytes([*a, *b]), u16::from_be_bytes([*c, *d]))
            }
        }
        Kind::None => return Err(Error::NotAllowed),
    })
}

type Sink<'f> = &'f mut dyn FnMut(Path, Value<'_>) -> Result<(), Error>;

/// Reads what the server wrote to `path`, handing each resource's path and value to `f`, each of them
/// checked to be under `path`.
pub fn decode(objects: &Objects, path: &Path, format: u16, payload: &[u8], f: Sink<'_>) -> Result<(), Error> {
    let mut checked = |p: Path, v: Value<'_>| {
        if !path.contains(&p) || p.resource.is_none() {
            return Err(Error::BadRequest);
        }
        f(p, v)
    };
    match format {
        FORMAT_TEXT | FORMAT_OPAQUE => {
            let resource = objects.writable(path)?;
            if resource.multiple || (format == FORMAT_OPAQUE) != (resource.kind == Kind::Opaque) {
                return Err(Error::UnsupportedFormat);
            }
            checked(*path, typed(resource.kind, payload, true)?)
        }
        FORMAT_TLV => decode_tlv(objects, path, payload, &mut checked),
        FORMAT_SENML_JSON => decode_senml(objects, payload, &mut checked),
        _ => Err(Error::UnsupportedFormat),
    }
}

fn decode_tlv(objects: &Objects, path: &Path, payload: &[u8], f: Sink<'_>) -> Result<(), Error> {
    let instance = path.instance.ok_or(Error::NotAllowed)?;
    for item in tlv::Reader::new(payload) {
        let item = item.map_err(|()| Error::BadRequest)?;
        match item.tag {
            // An instance wrapped round its resources, as some servers send for a write to the instance.
            Tag::ObjectInstance if path.resource.is_none() && item.id == instance => {
                decode_tlv(objects, path, item.value, f)?;
            }
            Tag::Resource => {
                let p = Path::resource(path.object, instance, item.id);
                let resource = objects.writable(&p)?;
                f(p, typed(resource.kind, item.value, false)?)?;
            }
            // Nothing writable here has several instances.
            Tag::MultipleResource | Tag::ResourceInstance | Tag::ObjectInstance => return Err(Error::BadRequest),
        }
    }
    Ok(())
}

fn decode_senml(objects: &Objects, payload: &[u8], f: Sink<'_>) -> Result<(), Error> {
    let bad = |_| Error::BadRequest;
    let text = core::str::from_utf8(payload).map_err(|_| Error::BadRequest)?;
    let mut reader = Reader::new(text);
    if reader.next_event().map_err(bad)? != Some(Event::ArrayStart) {
        return Err(Error::BadRequest);
    }
    let mut base = [0u8; 32];
    let mut base_length = 0;
    loop {
        match reader.next_event().map_err(bad)? {
            Some(Event::ObjectStart) => {}
            Some(Event::ArrayEnd) => return Ok(()),
            _ => return Err(Error::BadRequest),
        }
        let mut name = [0u8; 32];
        let mut name_length = 0;
        let mut strings = [0u8; 64];
        let mut value: Option<(u8, f64, bool, usize)> = None;
        loop {
            let key = match reader.next_event().map_err(bad)? {
                Some(Event::Key(key)) => key,
                Some(Event::ObjectEnd) => break,
                _ => return Err(Error::BadRequest),
            };
            let event = reader.next_event().map_err(bad)?.ok_or(Error::BadRequest)?;
            match (key, event) {
                (k, Event::Str(s)) if k.eq_str("bn") => {
                    base_length = s.unescape(&mut base).map_err(bad)?.len();
                }
                (k, Event::Str(s)) if k.eq_str("n") => {
                    name_length = s.unescape(&mut name).map_err(bad)?.len();
                }
                (k, Event::Number(n)) if k.eq_str("v") => value = Some((b'v', n.as_f64().map_err(bad)?, false, 0)),
                (k, Event::Bool(b)) if k.eq_str("vb") => value = Some((b'b', 0.0, b, 0)),
                (k, Event::Str(s)) if k.eq_str("vs") => {
                    let length = s.unescape(&mut strings).map_err(bad)?.len();
                    value = Some((b's', 0.0, false, length));
                }
                (k, Event::Str(s)) if k.eq_str("vlo") => {
                    let length = s.unescape(&mut strings).map_err(bad)?.len();
                    value = Some((b'l', 0.0, false, length));
                }
                (_, other) => reader.skip(other).map_err(bad)?,
            }
        }
        let mut full = [0u8; 64];
        full[..base_length].copy_from_slice(&base[..base_length]);
        full[base_length..base_length + name_length].copy_from_slice(&name[..name_length]);
        let full = core::str::from_utf8(&full[..base_length + name_length]).map_err(|_| Error::BadRequest)?;
        let path = Path::parse_text(full).ok_or(Error::BadRequest)?;
        let resource = objects.writable(&path)?;
        let (kind, number, boolean, length) = value.ok_or(Error::BadRequest)?;
        let given = match kind {
            b'v' if matches!(resource.kind, Kind::Integer | Kind::Time) => {
                if number % 1.0 != 0.0 {
                    return Err(Error::BadRequest);
                }
                Value::Integer(number as i64)
            }
            b'v' => Value::Float(number),
            b'b' => Value::Boolean(boolean),
            b's' => Value::String(&strings[..length]),
            _ => typed(Kind::ObjLink, &strings[..length], true)?,
        };
        f(path, given)?;
    }
}

/// A path's `pmin` and `pmax`, as Write-Attributes set them.
pub type Attributes<'a> = &'a dyn Fn(&Path) -> (Option<u32>, Option<u32>);

/// CoRE link format for Discover: the path itself, then each resource under it with its attributes.
pub fn discover(objects: &Objects, path: &Path, attributes: Attributes<'_>, out: &mut [u8]) -> Result<usize, Error> {
    let def = objects.def(path.object).ok_or(Error::NotFound)?;
    if def.id == 0 {
        return Err(Error::Unauthorized);
    }
    if path.instance.is_some_and(|i| i != 0) || path.resource_instance.is_some() {
        return Err(Error::NotFound);
    }
    let mut w = SliceWriter { out, at: 0 };
    let mut first = true;
    let mut link = |w: &mut SliceWriter<'_>, p: &Path| -> Result<(), Error> {
        if !core::mem::take(&mut first) {
            w.write_str(",").map_err(|_| Error::TooBig)?;
        }
        w.write_str("<").map_err(|_| Error::TooBig)?;
        p.write(w).map_err(|_| Error::TooBig)?;
        w.write_str(">").map_err(|_| Error::TooBig)?;
        let (pmin, pmax) = attributes(p);
        if let Some(pmin) = pmin {
            write!(w, ";pmin={pmin}").map_err(|_| Error::TooBig)?;
        }
        if let Some(pmax) = pmax {
            write!(w, ";pmax={pmax}").map_err(|_| Error::TooBig)?;
        }
        Ok(())
    };
    match (path.instance, path.resource) {
        (_, Some(_)) => {
            objects.resource(path)?;
            link(&mut w, path)?;
        }
        (Some(i), None) => {
            link(&mut w, path)?;
            for r in def.resources {
                link(&mut w, &Path::resource(def.id, i, r.id))?;
            }
        }
        (None, None) => {
            link(&mut w, path)?;
            link(&mut w, &Path::instance(def.id, 0))?;
            for r in def.resources {
                link(&mut w, &Path::resource(def.id, 0, r.id))?;
            }
        }
    }
    Ok(w.at)
}
