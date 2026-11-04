//! The sample's plant: a heated tank with a thermostat, as nodes under Objects/Plant in namespace 1, and the
//! physics that moves its temperature. Pure: `tools/opcua_host` runs the same on the host.

use hermes_kcore::opcua::binary::NodeId;
use hermes_kcore::opcua::ids;
use hermes_kcore::opcua::space::{AddressSpace, Handle, Key, Stored, Text};

pub const NAMESPACE_URI: &str = "urn:hermes:samples:opcua_server";
pub const APPLICATION_URI: &str = "urn:hermes:opcua";

pub struct Plant {
    pub temperature: Handle,
    pub setpoint: Handle,
    pub heater: Handle,
    pub mode: Handle,
    pub writes: Handle,
}

/// Adds the plant's nodes.
pub fn build<const N: usize>(space: &mut AddressSpace<N>) -> Plant {
    let objects = NodeId::numeric(0, ids::OBJECTS_FOLDER);
    let plant = NodeId::string(1, "Plant");
    space.add_folder(&objects, 1, Key::String("Plant"), "Plant").unwrap();
    let variable = |space: &mut AddressSpace<N>, id: &'static str, name, value, writable| {
        space
            .add_variable(&plant, 1, Key::String(id), name, value, writable)
            .unwrap()
    };
    Plant {
        temperature: variable(space, "Plant.Temperature", "Temperature", Stored::Double(15.0), false),
        setpoint: variable(space, "Plant.Setpoint", "Setpoint", Stored::Double(20.0), true),
        heater: variable(space, "Plant.HeaterOn", "HeaterOn", Stored::Boolean(false), false),
        mode: variable(
            space,
            "Plant.Mode",
            "Mode",
            Stored::String(Text::new("auto").unwrap()),
            true,
        ),
        writes: variable(space, "Plant.Writes", "Writes", Stored::UInt32(0), false),
    }
}

fn double<const N: usize>(space: &AddressSpace<N>, handle: Handle) -> f64 {
    match space.get(handle) {
        Some(Stored::Double(v)) => v,
        _ => 0.0,
    }
}

impl Plant {
    /// A tenth of a second: in "auto", the heater's on below the setpoint, and the tank warms by a tenth of a
    /// degree while it is, and cools by a twentieth while it isn't, never below 15. In any other mode it's off.
    pub fn step<const N: usize>(&self, space: &mut AddressSpace<N>, now: i64) {
        let temperature = double(space, self.temperature);
        let setpoint = double(space, self.setpoint);
        let auto = matches!(space.get(self.mode), Some(Stored::String(mode)) if mode.as_str() == "auto");
        let heating = auto && temperature < setpoint;
        // In hundredths, so that it's the same everywhere.
        let hundredths = (temperature * 100.0 + 0.5) as i64;
        let next = if heating {
            hundredths + 10
        } else {
            (hundredths - 5).max(1500)
        };
        let next = next as f64 / 100.0;
        let writes = space.writes(self.setpoint) + space.writes(self.mode);
        let _ = space.set(self.temperature, Stored::Double(next), now);
        let _ = space.set(self.heater, Stored::Boolean(heating), now);
        let _ = space.set(self.writes, Stored::UInt32(writes), now);
    }
}
