//! An LwM2M 1.1 client, after Zephyr's `subsys/net/lib/lwm2m`: OMA's Lightweight M2M over CoAP, as a device
//! talks to a management server. Registration, its updates within the lifetime, and deregistration; the
//! Security, Server and Device objects and IPSO's Temperature; the server's Read, Write, Execute, Discover,
//! Write-Attributes and Observe, with notifications; in TLV, SenML-JSON and plain text.
//!
//! [`client::Client`] is CoAP in and out as byte slices, with the time as a number: the kernel's
//! `hermes::net::lwm2m` gives it a UDP socket. [`objects::Objects`] holds the values.
//!
//! What isn't here: bootstrap, DTLS, queue mode, SMS, Send, composite operations, Create and Delete of
//! instances, the LwM2M-JSON and CBOR formats, block-wise transfer, and Observe on more than
//! [`client::OBSERVATIONS`] paths at a time.

pub mod client;
pub mod content;
pub mod objects;
pub mod tlv;

/// CoAP Content-Formats, as LwM2M uses them.
pub const FORMAT_TEXT: u16 = 0;
pub const FORMAT_LINK: u16 = 40;
pub const FORMAT_OPAQUE: u16 = 42;
pub const FORMAT_SENML_JSON: u16 = 110;
pub const FORMAT_TLV: u16 = 11542;

/// A path into the objects, as far as it goes: `/3303/0/5700`.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Path {
    pub object: u16,
    pub instance: Option<u16>,
    pub resource: Option<u16>,
    pub resource_instance: Option<u16>,
}

impl Path {
    pub const fn object(object: u16) -> Self {
        Self {
            object,
            instance: None,
            resource: None,
            resource_instance: None,
        }
    }

    pub const fn instance(object: u16, instance: u16) -> Self {
        Self {
            object,
            instance: Some(instance),
            resource: None,
            resource_instance: None,
        }
    }

    pub const fn resource(object: u16, instance: u16, resource: u16) -> Self {
        Self {
            object,
            instance: Some(instance),
            resource: Some(resource),
            resource_instance: None,
        }
    }

    /// How many levels it has, from 1 to 4.
    pub fn depth(&self) -> usize {
        1 + usize::from(self.instance.is_some())
            + usize::from(self.resource.is_some())
            + usize::from(self.resource_instance.is_some())
    }

    /// Whether `other` is this or something under it.
    pub fn contains(&self, other: &Path) -> bool {
        self.object == other.object
            && (self.instance.is_none() || self.instance == other.instance)
            && (self.resource.is_none() || self.resource == other.resource)
            && (self.resource_instance.is_none() || self.resource_instance == other.resource_instance)
    }

    /// From CoAP's Uri-Path segments, in order: one to four numbers.
    pub fn parse<'s>(segments: impl Iterator<Item = &'s [u8]>) -> Option<Self> {
        let mut ids = [None; 4];
        for (count, segment) in segments.enumerate() {
            let id: u16 = core::str::from_utf8(segment).ok()?.parse().ok()?;
            *ids.get_mut(count)? = Some(id);
        }
        Some(Self {
            object: ids[0]?,
            instance: ids[1],
            resource: ids[2],
            resource_instance: ids[3],
        })
    }

    /// Parses the text form, such as SenML's names: `/3/0/1` or `3/0/1`.
    pub fn parse_text(text: &str) -> Option<Self> {
        Self::parse(
            text.trim_start_matches('/')
                .split('/')
                .filter(|s| !s.is_empty())
                .map(str::as_bytes),
        )
    }

    /// Writes the text form.
    pub fn write(&self, out: &mut dyn core::fmt::Write) -> core::fmt::Result {
        write!(out, "/{}", self.object)?;
        for id in [self.instance, self.resource, self.resource_instance]
            .into_iter()
            .flatten()
        {
            write!(out, "/{id}")?;
        }
        Ok(())
    }
}

/// What a resource holds.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Value<'a> {
    Integer(i64),
    Float(f64),
    Boolean(bool),
    String(&'a [u8]),
    Opaque(&'a [u8]),
    /// Seconds since 1970.
    Time(i64),
    ObjLink(u16, u16),
}

/// A resource's type, from its object's definition.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Integer,
    Float,
    Boolean,
    String,
    Opaque,
    Time,
    ObjLink,
    /// Executable resources have no value.
    None,
}

/// Why the server's request can't be done, as the CoAP code that says so.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Error {
    /// 4.00
    BadRequest,
    /// 4.01: the Security object isn't for servers to see.
    Unauthorized,
    /// 4.04
    NotFound,
    /// 4.05: not an operation this resource has.
    NotAllowed,
    /// 4.06: not a format this can write.
    NotAcceptable,
    /// 4.15: not a format this can read.
    UnsupportedFormat,
    /// 5.00: the answer doesn't fit.
    TooBig,
}

impl Error {
    pub fn code(self) -> crate::net::coap::Code {
        use crate::net::coap::Code;
        match self {
            Error::BadRequest => Code(4, 0),
            Error::Unauthorized => Code(4, 1),
            Error::NotFound => Code(4, 4),
            Error::NotAllowed => Code(4, 5),
            Error::NotAcceptable => Code(4, 6),
            Error::UnsupportedFormat => Code(4, 15),
            Error::TooBig => Code(5, 0),
        }
    }
}

/// A short string kept by value.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Text<const N: usize> {
    bytes: [u8; N],
    length: usize,
}

impl<const N: usize> Text<N> {
    pub const fn new() -> Self {
        Self {
            bytes: [0; N],
            length: 0,
        }
    }

    /// As much of `value` as fits.
    pub fn from(value: &[u8]) -> Self {
        let mut text = Self::new();
        text.set(value);
        text
    }

    pub fn set(&mut self, value: &[u8]) -> bool {
        if value.len() > N {
            return false;
        }
        self.bytes[..value.len()].copy_from_slice(value);
        self.length = value.len();
        true
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes[..self.length]
    }
}

impl<const N: usize> Default for Text<N> {
    fn default() -> Self {
        Self::new()
    }
}

/// Writes into a byte slice through `core::fmt`, for numbers as text.
pub(crate) struct SliceWriter<'a> {
    pub out: &'a mut [u8],
    pub at: usize,
}

impl core::fmt::Write for SliceWriter<'_> {
    fn write_str(&mut self, text: &str) -> core::fmt::Result {
        let end = self.at + text.len();
        self.out
            .get_mut(self.at..end)
            .ok_or(core::fmt::Error)?
            .copy_from_slice(text.as_bytes());
        self.at = end;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
