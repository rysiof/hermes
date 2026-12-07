//! The objects this client has, each with one instance: OMA's Security (0), Server (1) and Device (3), and
//! IPSO's Temperature (3303) where it's wanted. Their resources' numbers, types and operations are from
//! OMA's registry, as Leshan's and Zephyr's models have them too.

use super::{Error, Kind, Path, Text, Value};

pub const READ: u8 = 1;
pub const WRITE: u8 = 2;
pub const EXECUTE: u8 = 4;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ResourceDef {
    pub id: u16,
    pub kind: Kind,
    pub ops: u8,
    pub multiple: bool,
}

const fn r(id: u16, kind: Kind, ops: u8) -> ResourceDef {
    ResourceDef {
        id,
        kind,
        ops,
        multiple: false,
    }
}

const fn multi(id: u16, kind: Kind, ops: u8) -> ResourceDef {
    ResourceDef {
        id,
        kind,
        ops,
        multiple: true,
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ObjectDef {
    pub id: u16,
    /// Said in registration when it's not 1.0.
    pub version: Option<&'static str>,
    pub resources: &'static [ResourceDef],
}

impl ObjectDef {
    pub fn resource(&self, id: u16) -> Option<ResourceDef> {
        self.resources.iter().find(|r| r.id == id).copied()
    }
}

pub const SECURITY: ObjectDef = ObjectDef {
    id: 0,
    version: None,
    resources: &[
        r(0, Kind::String, 0),
        r(1, Kind::Boolean, 0),
        r(2, Kind::Integer, 0),
        r(3, Kind::Opaque, 0),
        r(5, Kind::Opaque, 0),
        r(10, Kind::Integer, 0),
    ],
};

pub const SERVER: ObjectDef = ObjectDef {
    id: 1,
    version: Some("1.1"),
    resources: &[
        r(0, Kind::Integer, READ),
        r(1, Kind::Integer, READ | WRITE),
        r(2, Kind::Integer, READ | WRITE),
        r(3, Kind::Integer, READ | WRITE),
        r(4, Kind::None, EXECUTE),
        r(6, Kind::Boolean, READ | WRITE),
        r(7, Kind::String, READ | WRITE),
        r(8, Kind::None, EXECUTE),
    ],
};

pub const DEVICE: ObjectDef = ObjectDef {
    id: 3,
    version: None,
    resources: &[
        r(0, Kind::String, READ),
        r(1, Kind::String, READ),
        r(2, Kind::String, READ),
        r(3, Kind::String, READ),
        r(4, Kind::None, EXECUTE),
        multi(6, Kind::Integer, READ),
        multi(11, Kind::Integer, READ),
        r(13, Kind::Time, READ | WRITE),
        r(14, Kind::String, READ | WRITE),
        r(16, Kind::String, READ),
        r(17, Kind::String, READ),
        r(18, Kind::String, READ),
        r(19, Kind::String, READ),
    ],
};

pub const TEMPERATURE: ObjectDef = ObjectDef {
    id: 3303,
    version: None,
    resources: &[
        r(5601, Kind::Float, READ),
        r(5602, Kind::Float, READ),
        r(5603, Kind::Float, READ),
        r(5604, Kind::Float, READ),
        r(5605, Kind::None, EXECUTE),
        r(5700, Kind::Float, READ),
        r(5701, Kind::String, READ),
        r(5750, Kind::String, READ | WRITE),
    ],
};

/// What the Device object says of the device.
#[derive(Clone, Copy, Debug)]
pub struct Device {
    pub manufacturer: &'static str,
    pub model: &'static str,
    pub serial: &'static str,
    pub firmware: &'static str,
    pub device_type: &'static str,
    pub hardware_version: &'static str,
    pub software_version: &'static str,
}

/// IPSO's Temperature, in degrees Celsius unless its units say otherwise.
#[derive(Clone, Copy, Debug)]
pub struct Temperature {
    pub value: f64,
    pub min_measured: f64,
    pub max_measured: f64,
    pub min_range: f64,
    pub max_range: f64,
    pub units: &'static str,
    pub application: Text<32>,
}

impl Temperature {
    pub fn new(value: f64, min_range: f64, max_range: f64) -> Self {
        Self {
            value,
            min_measured: value,
            max_measured: value,
            min_range,
            max_range,
            units: "Cel",
            application: Text::new(),
        }
    }

    /// A new reading, which moves the least and most seen.
    pub fn measured(&mut self, value: f64) {
        self.value = value;
        self.min_measured = self.min_measured.min(value);
        self.max_measured = self.max_measured.max(value);
    }
}

/// The values of every object's instance 0.
#[derive(Clone, Copy, Debug)]
pub struct Objects {
    pub server_uri: Text<64>,
    /// 3 for NoSec; 0 for a PSK and 2 for certificates, over DTLS (`LWM2M_DTLS_SUPPORT`).
    pub security_mode: i64,
    pub short_id: u16,
    /// In seconds.
    pub lifetime: u32,
    pub default_pmin: u32,
    pub default_pmax: u32,
    pub notification_storing: bool,
    pub binding: Text<4>,
    pub device: Device,
    /// Device's current time is the uptime plus this, in seconds.
    pub time_offset: i64,
    pub utc_offset: Text<8>,
    pub temperature: Option<Temperature>,
    /// The uptime, in seconds, as of the last thing the client did.
    pub uptime: i64,
}

impl Objects {
    pub fn new(server_uri: &[u8], lifetime: u32, device: Device, temperature: Option<Temperature>) -> Self {
        Self {
            server_uri: Text::from(server_uri),
            security_mode: 3,
            short_id: 101,
            lifetime,
            default_pmin: 1,
            default_pmax: 60,
            notification_storing: false,
            binding: Text::from(b"U"),
            device,
            time_offset: 0,
            utc_offset: Text::from(b"+00:00"),
            temperature,
            uptime: 0,
        }
    }

    /// The objects there are, in order.
    pub fn defs(&self) -> impl Iterator<Item = &'static ObjectDef> {
        [&SECURITY, &SERVER, &DEVICE]
            .into_iter()
            .chain(self.temperature.is_some().then_some(&TEMPERATURE))
    }

    pub fn def(&self, object: u16) -> Option<&'static ObjectDef> {
        self.defs().find(|d| d.id == object)
    }

    /// The resource a path names, checked to be there and for the server to touch.
    pub fn resource(&self, path: &Path) -> Result<ResourceDef, Error> {
        let def = self.def(path.object).ok_or(Error::NotFound)?;
        if def.id == SECURITY.id {
            return Err(Error::Unauthorized);
        }
        if path.instance.is_some_and(|i| i != 0) {
            return Err(Error::NotFound);
        }
        let resource = def
            .resource(path.resource.ok_or(Error::NotAllowed)?)
            .ok_or(Error::NotFound)?;
        if path.resource_instance.is_some() && !resource.multiple {
            return Err(Error::NotFound);
        }
        Ok(resource)
    }

    /// A multiple resource's instances' numbers.
    fn instances_of(&self, object: u16, resource: u16) -> &'static [u16] {
        match (object, resource) {
            (3, 6) | (3, 11) => &[0],
            _ => &[],
        }
    }

    /// One value: of a single resource, or of one instance of a multiple one.
    pub fn value(&self, object: u16, resource: u16, instance: Option<u16>) -> Result<Value<'_>, Error> {
        let s = |text: &'static str| Ok(Value::String(text.as_bytes()));
        let d = &self.device;
        match (object, resource, instance) {
            (1, 0, None) => Ok(Value::Integer(i64::from(self.short_id))),
            (1, 1, None) => Ok(Value::Integer(i64::from(self.lifetime))),
            (1, 2, None) => Ok(Value::Integer(i64::from(self.default_pmin))),
            (1, 3, None) => Ok(Value::Integer(i64::from(self.default_pmax))),
            (1, 6, None) => Ok(Value::Boolean(self.notification_storing)),
            (1, 7, None) => Ok(Value::String(self.binding.as_bytes())),
            (3, 0, None) => s(d.manufacturer),
            (3, 1, None) => s(d.model),
            (3, 2, None) => s(d.serial),
            (3, 3, None) => s(d.firmware),
            // DC power, and no error.
            (3, 6, Some(0)) => Ok(Value::Integer(0)),
            (3, 11, Some(0)) => Ok(Value::Integer(0)),
            (3, 13, None) => Ok(Value::Time(self.uptime + self.time_offset)),
            (3, 14, None) => Ok(Value::String(self.utc_offset.as_bytes())),
            (3, 16, None) => s("U"),
            (3, 17, None) => s(d.device_type),
            (3, 18, None) => s(d.hardware_version),
            (3, 19, None) => s(d.software_version),
            (3303, _, None) => {
                let t = self.temperature.as_ref().ok_or(Error::NotFound)?;
                match resource {
                    5601 => Ok(Value::Float(t.min_measured)),
                    5602 => Ok(Value::Float(t.max_measured)),
                    5603 => Ok(Value::Float(t.min_range)),
                    5604 => Ok(Value::Float(t.max_range)),
                    5700 => Ok(Value::Float(t.value)),
                    5701 => s(t.units),
                    5750 => Ok(Value::String(t.application.as_bytes())),
                    _ => Err(Error::NotFound),
                }
            }
            _ => Err(Error::NotFound),
        }
    }

    /// Everything readable under a path, in order, each with its full path. A path to one resource that
    /// can't be read is an error; under an instance or object, those are passed over.
    pub fn visit<'s>(
        &'s self,
        path: &Path,
        f: &mut dyn FnMut(Path, Value<'s>) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let def = self.def(path.object).ok_or(Error::NotFound)?;
        if def.id == SECURITY.id {
            return Err(Error::Unauthorized);
        }
        if path.instance.is_some_and(|i| i != 0) {
            return Err(Error::NotFound);
        }
        if path.resource.is_some() {
            let resource = self.resource(path)?;
            if resource.ops & READ == 0 {
                return Err(Error::NotAllowed);
            }
            return self.visit_resource(def.id, resource, path.resource_instance, f);
        }
        for resource in def.resources.iter().filter(|r| r.ops & READ != 0) {
            self.visit_resource(def.id, *resource, None, f)?;
        }
        Ok(())
    }

    fn visit_resource<'s>(
        &'s self,
        object: u16,
        resource: ResourceDef,
        only: Option<u16>,
        f: &mut dyn FnMut(Path, Value<'s>) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let base = Path::resource(object, 0, resource.id);
        if !resource.multiple {
            return f(base, self.value(object, resource.id, None)?);
        }
        let instances = self.instances_of(object, resource.id);
        if let Some(only) = only
            && !instances.contains(&only)
        {
            return Err(Error::NotFound);
        }
        for instance in instances.iter().filter(|i| only.is_none_or(|o| o == **i)) {
            let path = Path {
                resource_instance: Some(*instance),
                ..base
            };
            f(path, self.value(object, resource.id, Some(*instance))?)?;
        }
        Ok(())
    }

    /// Whether this resource may be written, saying why not.
    pub fn writable(&self, path: &Path) -> Result<ResourceDef, Error> {
        let resource = self.resource(path)?;
        if resource.ops & WRITE == 0 {
            return Err(Error::NotAllowed);
        }
        Ok(resource)
    }

    /// Writes one resource, already known to be writable, converting what the format gave as it allows.
    pub fn write(&mut self, path: &Path, value: Value<'_>) -> Result<(), Error> {
        let resource = self.writable(path)?;
        let integer = |value: Value<'_>| match value {
            Value::Integer(n) | Value::Time(n) => Ok(n),
            Value::Float(f) if f % 1.0 == 0.0 && f > -9.0e15 && f < 9.0e15 => Ok(f as i64),
            _ => Err(Error::BadRequest),
        };
        let positive = |value: Value<'_>| u32::try_from(integer(value)?).map_err(|_| Error::BadRequest);
        fn text(value: Value<'_>) -> Result<&[u8], Error> {
            match value {
                Value::String(bytes) => Ok(bytes),
                _ => Err(Error::BadRequest),
            }
        }
        match (path.object, resource.id) {
            (1, 1) => {
                let lifetime = positive(value)?;
                if lifetime == 0 {
                    return Err(Error::BadRequest);
                }
                self.lifetime = lifetime;
            }
            (1, 2) => self.default_pmin = positive(value)?,
            (1, 3) => self.default_pmax = positive(value)?,
            (1, 6) => {
                self.notification_storing = match value {
                    Value::Boolean(b) => b,
                    _ => return Err(Error::BadRequest),
                }
            }
            (1, 7) => {
                let binding = text(value)?;
                // Only UDP, which is all this has.
                if binding != b"U" {
                    return Err(Error::BadRequest);
                }
            }
            (3, 13) => self.time_offset = integer(value)? - self.uptime,
            (3, 14) => {
                if !self.utc_offset.set(text(value)?) {
                    return Err(Error::BadRequest);
                }
            }
            (3303, 5750) => {
                let t = self.temperature.as_mut().ok_or(Error::NotFound)?;
                if !t.application.set(text(value)?) {
                    return Err(Error::BadRequest);
                }
            }
            _ => return Err(Error::NotAllowed),
        }
        Ok(())
    }

    /// Whether this resource may be executed.
    pub fn executable(&self, path: &Path) -> Result<(), Error> {
        let resource = self.resource(path)?;
        if resource.ops & EXECUTE == 0 || path.resource_instance.is_some() {
            return Err(Error::NotAllowed);
        }
        Ok(())
    }
}
