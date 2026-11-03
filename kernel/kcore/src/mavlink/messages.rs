//! The messages, made by `tools/mavgen/mavgen.py` from `tools/mavgen/messages.xml`, which is MAVLink's own
//! definitions: don't change this by hand. Fields are in wire order, largest first, extensions last.

use super::{Message, wire};

/// The heartbeat message shows that a system or component is present and responding. The type and autopilot fields (along with the message component id), allow the receiving system to treat further messages from this system appropriately (e.g. by laying out the user interface based on the autopilot). This microservice is documented at https://mavlink.io/en/services/heartbeat.html
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct Heartbeat {
    /// A bitfield for use for autopilot-specific flags
    pub custom_mode: u32,
    /// Vehicle or component type. For a flight controller component the vehicle type (quadrotor, helicopter, etc.). For other components the component type (e.g. camera, gimbal, etc.). This should be used in preference to component id for identifying the component type.
    pub mav_type: u8,
    /// Autopilot type / class. Use MAV_AUTOPILOT_INVALID for components that are not flight controllers.
    pub autopilot: u8,
    /// System mode bitmap.
    pub base_mode: u8,
    /// System status flag.
    pub system_status: u8,
    /// MAVLink version, not writable by user, gets added by protocol because of magic data type: uint8_t_mavlink_version
    pub mavlink_version: u8,
}

impl Message for Heartbeat {
    const ID: u32 = 0;
    const NAME: &'static str = "HEARTBEAT";
    const CRC_EXTRA: u8 = 50;
    const LEN: usize = 9;
    const BASE_LEN: usize = 9;

    fn encode(&self, out: &mut [u8]) {
        out[0..4].copy_from_slice(&self.custom_mode.to_le_bytes());
        out[4] = self.mav_type;
        out[5] = self.autopilot;
        out[6] = self.base_mode;
        out[7] = self.system_status;
        out[8] = self.mavlink_version;
    }

    fn decode(p: &[u8]) -> Self {
        Self {
            custom_mode: u32::from_le_bytes(wire::bytes(p, 0)),
            mav_type: p[4],
            autopilot: p[5],
            base_mode: p[6],
            system_status: p[7],
            mavlink_version: p[8],
        }
    }
}

/// Sensor and subsystem status information. Provides a compact representation of sensor/subsystem status and a few other basic statistics.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct SysStatus {
    /// Bitmap showing which onboard controllers and sensors are present. Value of 0: not present. Value of 1: present.
    pub onboard_control_sensors_present: u32,
    /// Bitmap showing which onboard controllers and sensors are enabled: Value of 0: not enabled. Value of 1: enabled.
    pub onboard_control_sensors_enabled: u32,
    /// Bitmap showing which onboard controllers and sensors have an error (or are operational). Value of 0: error. Value of 1: healthy.
    pub onboard_control_sensors_health: u32,
    /// Maximum usage in percent of the mainloop time. Values: [0-1000] - should always be below 1000 In d%.
    pub load: u16,
    /// Battery voltage, UINT16_MAX: Voltage not sent by autopilot. Value is ambiguous on multi-battery systems. BATTERY_STATUS is a recommended alternative. In mV.
    pub voltage_battery: u16,
    /// Battery current, -1: Current not sent by autopilot. Value may overflow/rollover for very high currents (> 327.67A). Value is ambiguous on multi-battery systems. BATTERY_STATUS is a recommended alternative. In cA.
    pub current_battery: i16,
    /// Communication drop rate, (UART, I2C, SPI, CAN), dropped packets on all links (packets that were corrupted on reception on the MAV) In c%.
    pub drop_rate_comm: u16,
    /// Communication errors (UART, I2C, SPI, CAN), dropped packets on all links (packets that were corrupted on reception on the MAV)
    pub errors_comm: u16,
    /// Autopilot-specific errors
    pub errors_count1: u16,
    /// Autopilot-specific errors
    pub errors_count2: u16,
    /// Autopilot-specific errors
    pub errors_count3: u16,
    /// Autopilot-specific errors
    pub errors_count4: u16,
    /// Battery energy remaining, -1: Battery remaining energy not sent by autopilot. Value is ambiguous on multi-battery systems. BATTERY_STATUS is a recommended alternative. In %.
    pub battery_remaining: i8,
    /// Bitmap showing which onboard controllers and sensors are present. Value of 0: not present. Value of 1: present. An extension: zero from a sender that doesn't know it.
    pub onboard_control_sensors_present_extended: u32,
    /// Bitmap showing which onboard controllers and sensors are enabled: Value of 0: not enabled. Value of 1: enabled. An extension: zero from a sender that doesn't know it.
    pub onboard_control_sensors_enabled_extended: u32,
    /// Bitmap showing which onboard controllers and sensors have an error (or are operational). Value of 0: error. Value of 1: healthy. An extension: zero from a sender that doesn't know it.
    pub onboard_control_sensors_health_extended: u32,
}

impl Message for SysStatus {
    const ID: u32 = 1;
    const NAME: &'static str = "SYS_STATUS";
    const CRC_EXTRA: u8 = 124;
    const LEN: usize = 43;
    const BASE_LEN: usize = 31;

    fn encode(&self, out: &mut [u8]) {
        out[0..4].copy_from_slice(&self.onboard_control_sensors_present.to_le_bytes());
        out[4..8].copy_from_slice(&self.onboard_control_sensors_enabled.to_le_bytes());
        out[8..12].copy_from_slice(&self.onboard_control_sensors_health.to_le_bytes());
        out[12..14].copy_from_slice(&self.load.to_le_bytes());
        out[14..16].copy_from_slice(&self.voltage_battery.to_le_bytes());
        out[16..18].copy_from_slice(&self.current_battery.to_le_bytes());
        out[18..20].copy_from_slice(&self.drop_rate_comm.to_le_bytes());
        out[20..22].copy_from_slice(&self.errors_comm.to_le_bytes());
        out[22..24].copy_from_slice(&self.errors_count1.to_le_bytes());
        out[24..26].copy_from_slice(&self.errors_count2.to_le_bytes());
        out[26..28].copy_from_slice(&self.errors_count3.to_le_bytes());
        out[28..30].copy_from_slice(&self.errors_count4.to_le_bytes());
        out[30] = self.battery_remaining as u8;
        out[31..35].copy_from_slice(&self.onboard_control_sensors_present_extended.to_le_bytes());
        out[35..39].copy_from_slice(&self.onboard_control_sensors_enabled_extended.to_le_bytes());
        out[39..43].copy_from_slice(&self.onboard_control_sensors_health_extended.to_le_bytes());
    }

    fn decode(p: &[u8]) -> Self {
        Self {
            onboard_control_sensors_present: u32::from_le_bytes(wire::bytes(p, 0)),
            onboard_control_sensors_enabled: u32::from_le_bytes(wire::bytes(p, 4)),
            onboard_control_sensors_health: u32::from_le_bytes(wire::bytes(p, 8)),
            load: u16::from_le_bytes(wire::bytes(p, 12)),
            voltage_battery: u16::from_le_bytes(wire::bytes(p, 14)),
            current_battery: i16::from_le_bytes(wire::bytes(p, 16)),
            drop_rate_comm: u16::from_le_bytes(wire::bytes(p, 18)),
            errors_comm: u16::from_le_bytes(wire::bytes(p, 20)),
            errors_count1: u16::from_le_bytes(wire::bytes(p, 22)),
            errors_count2: u16::from_le_bytes(wire::bytes(p, 24)),
            errors_count3: u16::from_le_bytes(wire::bytes(p, 26)),
            errors_count4: u16::from_le_bytes(wire::bytes(p, 28)),
            battery_remaining: p[30] as i8,
            onboard_control_sensors_present_extended: u32::from_le_bytes(wire::bytes(p, 31)),
            onboard_control_sensors_enabled_extended: u32::from_le_bytes(wire::bytes(p, 35)),
            onboard_control_sensors_health_extended: u32::from_le_bytes(wire::bytes(p, 39)),
        }
    }
}

/// Request to read the onboard parameter with the param_id string id. Onboard parameters are stored as key[const char*] -> value[float]. This allows to send a parameter to any other component (such as the GCS) without the need of previous knowledge of possible parameter names. Thus the same GCS can store different parameters for different autopilots. See also https://mavlink.io/en/services/parameter.html for a full documentation of QGroundControl and IMU code.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct ParamRequestRead {
    /// Parameter index. Send -1 to use the param ID field as identifier (else the param id will be ignored)
    pub param_index: i16,
    /// System ID
    pub target_system: u8,
    /// Component ID
    pub target_component: u8,
    /// Onboard parameter id, terminated by NULL if the length is less than 16 human-readable chars and WITHOUT null termination (NULL) byte if the length is exactly 16 chars - applications have to provide 16+1 bytes storage if the ID is stored as string. Encoded as 7-bit ASCII.
    pub param_id: [u8; 16],
}

impl Message for ParamRequestRead {
    const ID: u32 = 20;
    const NAME: &'static str = "PARAM_REQUEST_READ";
    const CRC_EXTRA: u8 = 214;
    const LEN: usize = 20;
    const BASE_LEN: usize = 20;

    fn encode(&self, out: &mut [u8]) {
        out[0..2].copy_from_slice(&self.param_index.to_le_bytes());
        out[2] = self.target_system;
        out[3] = self.target_component;
        out[4..20].copy_from_slice(&self.param_id);
    }

    fn decode(p: &[u8]) -> Self {
        Self {
            param_index: i16::from_le_bytes(wire::bytes(p, 0)),
            target_system: p[2],
            target_component: p[3],
            param_id: wire::bytes(p, 4),
        }
    }
}

/// Request all parameters of this component. After this request, all parameters are emitted. The parameter microservice is documented at https://mavlink.io/en/services/parameter.html
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct ParamRequestList {
    /// System ID
    pub target_system: u8,
    /// Component ID
    pub target_component: u8,
}

impl Message for ParamRequestList {
    const ID: u32 = 21;
    const NAME: &'static str = "PARAM_REQUEST_LIST";
    const CRC_EXTRA: u8 = 159;
    const LEN: usize = 2;
    const BASE_LEN: usize = 2;

    fn encode(&self, out: &mut [u8]) {
        out[0] = self.target_system;
        out[1] = self.target_component;
    }

    fn decode(p: &[u8]) -> Self {
        Self {
            target_system: p[0],
            target_component: p[1],
        }
    }
}

/// Emit the value of a onboard parameter. The inclusion of param_count and param_index in the message allows the recipient to keep track of received parameters and allows him to re-request missing parameters after a loss or timeout. The parameter microservice is documented at https://mavlink.io/en/services/parameter.html
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct ParamValue {
    /// Onboard parameter value
    pub param_value: f32,
    /// Total number of onboard parameters
    pub param_count: u16,
    /// Index of this onboard parameter
    pub param_index: u16,
    /// Onboard parameter id, terminated by NULL if the length is less than 16 human-readable chars and WITHOUT null termination (NULL) byte if the length is exactly 16 chars - applications have to provide 16+1 bytes storage if the ID is stored as string. Encoded as 7-bit ASCII.
    pub param_id: [u8; 16],
    /// Onboard parameter type.
    pub param_type: u8,
}

impl Message for ParamValue {
    const ID: u32 = 22;
    const NAME: &'static str = "PARAM_VALUE";
    const CRC_EXTRA: u8 = 220;
    const LEN: usize = 25;
    const BASE_LEN: usize = 25;

    fn encode(&self, out: &mut [u8]) {
        out[0..4].copy_from_slice(&self.param_value.to_le_bytes());
        out[4..6].copy_from_slice(&self.param_count.to_le_bytes());
        out[6..8].copy_from_slice(&self.param_index.to_le_bytes());
        out[8..24].copy_from_slice(&self.param_id);
        out[24] = self.param_type;
    }

    fn decode(p: &[u8]) -> Self {
        Self {
            param_value: f32::from_le_bytes(wire::bytes(p, 0)),
            param_count: u16::from_le_bytes(wire::bytes(p, 4)),
            param_index: u16::from_le_bytes(wire::bytes(p, 6)),
            param_id: wire::bytes(p, 8),
            param_type: p[24],
        }
    }
}

/// Set a parameter value (write new value to permanent storage). The receiving component should acknowledge the new parameter value by broadcasting a PARAM_VALUE message (broadcasting ensures that multiple GCS all have an up-to-date list of all parameters). If the sending GCS did not receive a PARAM_VALUE within its timeout time, it should re-send the PARAM_SET message. The parameter microservice is documented at https://mavlink.io/en/services/parameter.html.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct ParamSet {
    /// Onboard parameter value
    pub param_value: f32,
    /// System ID
    pub target_system: u8,
    /// Component ID
    pub target_component: u8,
    /// Onboard parameter id, terminated by NULL if the length is less than 16 human-readable chars and WITHOUT null termination (NULL) byte if the length is exactly 16 chars - applications have to provide 16+1 bytes storage if the ID is stored as string. Encoded as 7-bit ASCII.
    pub param_id: [u8; 16],
    /// Onboard parameter type.
    pub param_type: u8,
}

impl Message for ParamSet {
    const ID: u32 = 23;
    const NAME: &'static str = "PARAM_SET";
    const CRC_EXTRA: u8 = 168;
    const LEN: usize = 23;
    const BASE_LEN: usize = 23;

    fn encode(&self, out: &mut [u8]) {
        out[0..4].copy_from_slice(&self.param_value.to_le_bytes());
        out[4] = self.target_system;
        out[5] = self.target_component;
        out[6..22].copy_from_slice(&self.param_id);
        out[22] = self.param_type;
    }

    fn decode(p: &[u8]) -> Self {
        Self {
            param_value: f32::from_le_bytes(wire::bytes(p, 0)),
            target_system: p[4],
            target_component: p[5],
            param_id: wire::bytes(p, 6),
            param_type: p[22],
        }
    }
}

/// The attitude in the aeronautical frame (right-handed, Z-down, Y-right, X-front, ZYX, intrinsic).
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct Attitude {
    /// Timestamp (time since system boot). In ms.
    pub time_boot_ms: u32,
    /// Roll angle (-pi..+pi) In rad.
    pub roll: f32,
    /// Pitch angle (-pi..+pi) In rad.
    pub pitch: f32,
    /// Yaw angle (-pi..+pi) In rad.
    pub yaw: f32,
    /// Roll angular speed In rad/s.
    pub rollspeed: f32,
    /// Pitch angular speed In rad/s.
    pub pitchspeed: f32,
    /// Yaw angular speed In rad/s.
    pub yawspeed: f32,
}

impl Message for Attitude {
    const ID: u32 = 30;
    const NAME: &'static str = "ATTITUDE";
    const CRC_EXTRA: u8 = 39;
    const LEN: usize = 28;
    const BASE_LEN: usize = 28;

    fn encode(&self, out: &mut [u8]) {
        out[0..4].copy_from_slice(&self.time_boot_ms.to_le_bytes());
        out[4..8].copy_from_slice(&self.roll.to_le_bytes());
        out[8..12].copy_from_slice(&self.pitch.to_le_bytes());
        out[12..16].copy_from_slice(&self.yaw.to_le_bytes());
        out[16..20].copy_from_slice(&self.rollspeed.to_le_bytes());
        out[20..24].copy_from_slice(&self.pitchspeed.to_le_bytes());
        out[24..28].copy_from_slice(&self.yawspeed.to_le_bytes());
    }

    fn decode(p: &[u8]) -> Self {
        Self {
            time_boot_ms: u32::from_le_bytes(wire::bytes(p, 0)),
            roll: f32::from_le_bytes(wire::bytes(p, 4)),
            pitch: f32::from_le_bytes(wire::bytes(p, 8)),
            yaw: f32::from_le_bytes(wire::bytes(p, 12)),
            rollspeed: f32::from_le_bytes(wire::bytes(p, 16)),
            pitchspeed: f32::from_le_bytes(wire::bytes(p, 20)),
            yawspeed: f32::from_le_bytes(wire::bytes(p, 24)),
        }
    }
}

/// The filtered global position (e.g. fused GPS and accelerometers). The position is in GPS-frame (right-handed, Z-up). It is designed as scaled integer message since the resolution of float is not sufficient.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct GlobalPositionInt {
    /// Timestamp (time since system boot). In ms.
    pub time_boot_ms: u32,
    /// Latitude, expressed In degE7.
    pub lat: i32,
    /// Longitude, expressed In degE7.
    pub lon: i32,
    /// Altitude (MSL). Note that virtually all GPS modules provide both WGS84 and MSL. In mm.
    pub alt: i32,
    /// Altitude above home In mm.
    pub relative_alt: i32,
    /// Ground X Speed (Latitude, positive north) In cm/s.
    pub vx: i16,
    /// Ground Y Speed (Longitude, positive east) In cm/s.
    pub vy: i16,
    /// Ground Z Speed (Altitude, positive down) In cm/s.
    pub vz: i16,
    /// Vehicle heading (yaw angle), 0.0..359.99 degrees. If unknown, set to: UINT16_MAX In cdeg.
    pub hdg: u16,
}

impl Message for GlobalPositionInt {
    const ID: u32 = 33;
    const NAME: &'static str = "GLOBAL_POSITION_INT";
    const CRC_EXTRA: u8 = 104;
    const LEN: usize = 28;
    const BASE_LEN: usize = 28;

    fn encode(&self, out: &mut [u8]) {
        out[0..4].copy_from_slice(&self.time_boot_ms.to_le_bytes());
        out[4..8].copy_from_slice(&self.lat.to_le_bytes());
        out[8..12].copy_from_slice(&self.lon.to_le_bytes());
        out[12..16].copy_from_slice(&self.alt.to_le_bytes());
        out[16..20].copy_from_slice(&self.relative_alt.to_le_bytes());
        out[20..22].copy_from_slice(&self.vx.to_le_bytes());
        out[22..24].copy_from_slice(&self.vy.to_le_bytes());
        out[24..26].copy_from_slice(&self.vz.to_le_bytes());
        out[26..28].copy_from_slice(&self.hdg.to_le_bytes());
    }

    fn decode(p: &[u8]) -> Self {
        Self {
            time_boot_ms: u32::from_le_bytes(wire::bytes(p, 0)),
            lat: i32::from_le_bytes(wire::bytes(p, 4)),
            lon: i32::from_le_bytes(wire::bytes(p, 8)),
            alt: i32::from_le_bytes(wire::bytes(p, 12)),
            relative_alt: i32::from_le_bytes(wire::bytes(p, 16)),
            vx: i16::from_le_bytes(wire::bytes(p, 20)),
            vy: i16::from_le_bytes(wire::bytes(p, 22)),
            vz: i16::from_le_bytes(wire::bytes(p, 24)),
            hdg: u16::from_le_bytes(wire::bytes(p, 26)),
        }
    }
}

/// The PPM values of the RC channels received. The standard PPM modulation is as follows: 1000 microseconds: 0%, 2000 microseconds: 100%. A value of UINT16_MAX implies the channel is unused. Individual receivers/transmitters might violate this specification.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct RcChannels {
    /// Timestamp (time since system boot). In ms.
    pub time_boot_ms: u32,
    /// RC channel 1 value. In us.
    pub chan1_raw: u16,
    /// RC channel 2 value. In us.
    pub chan2_raw: u16,
    /// RC channel 3 value. In us.
    pub chan3_raw: u16,
    /// RC channel 4 value. In us.
    pub chan4_raw: u16,
    /// RC channel 5 value. In us.
    pub chan5_raw: u16,
    /// RC channel 6 value. In us.
    pub chan6_raw: u16,
    /// RC channel 7 value. In us.
    pub chan7_raw: u16,
    /// RC channel 8 value. In us.
    pub chan8_raw: u16,
    /// RC channel 9 value. In us.
    pub chan9_raw: u16,
    /// RC channel 10 value. In us.
    pub chan10_raw: u16,
    /// RC channel 11 value. In us.
    pub chan11_raw: u16,
    /// RC channel 12 value. In us.
    pub chan12_raw: u16,
    /// RC channel 13 value. In us.
    pub chan13_raw: u16,
    /// RC channel 14 value. In us.
    pub chan14_raw: u16,
    /// RC channel 15 value. In us.
    pub chan15_raw: u16,
    /// RC channel 16 value. In us.
    pub chan16_raw: u16,
    /// RC channel 17 value. In us.
    pub chan17_raw: u16,
    /// RC channel 18 value. In us.
    pub chan18_raw: u16,
    /// Total number of RC channels being received. This can be larger than 18, indicating that more channels are available but not given in this message. This value should be 0 when no RC channels are available.
    pub chancount: u8,
    /// Receive signal strength indicator in device-dependent units/scale. Values: [0-254], UINT8_MAX: invalid/unknown.
    pub rssi: u8,
}

impl Message for RcChannels {
    const ID: u32 = 65;
    const NAME: &'static str = "RC_CHANNELS";
    const CRC_EXTRA: u8 = 118;
    const LEN: usize = 42;
    const BASE_LEN: usize = 42;

    fn encode(&self, out: &mut [u8]) {
        out[0..4].copy_from_slice(&self.time_boot_ms.to_le_bytes());
        out[4..6].copy_from_slice(&self.chan1_raw.to_le_bytes());
        out[6..8].copy_from_slice(&self.chan2_raw.to_le_bytes());
        out[8..10].copy_from_slice(&self.chan3_raw.to_le_bytes());
        out[10..12].copy_from_slice(&self.chan4_raw.to_le_bytes());
        out[12..14].copy_from_slice(&self.chan5_raw.to_le_bytes());
        out[14..16].copy_from_slice(&self.chan6_raw.to_le_bytes());
        out[16..18].copy_from_slice(&self.chan7_raw.to_le_bytes());
        out[18..20].copy_from_slice(&self.chan8_raw.to_le_bytes());
        out[20..22].copy_from_slice(&self.chan9_raw.to_le_bytes());
        out[22..24].copy_from_slice(&self.chan10_raw.to_le_bytes());
        out[24..26].copy_from_slice(&self.chan11_raw.to_le_bytes());
        out[26..28].copy_from_slice(&self.chan12_raw.to_le_bytes());
        out[28..30].copy_from_slice(&self.chan13_raw.to_le_bytes());
        out[30..32].copy_from_slice(&self.chan14_raw.to_le_bytes());
        out[32..34].copy_from_slice(&self.chan15_raw.to_le_bytes());
        out[34..36].copy_from_slice(&self.chan16_raw.to_le_bytes());
        out[36..38].copy_from_slice(&self.chan17_raw.to_le_bytes());
        out[38..40].copy_from_slice(&self.chan18_raw.to_le_bytes());
        out[40] = self.chancount;
        out[41] = self.rssi;
    }

    fn decode(p: &[u8]) -> Self {
        Self {
            time_boot_ms: u32::from_le_bytes(wire::bytes(p, 0)),
            chan1_raw: u16::from_le_bytes(wire::bytes(p, 4)),
            chan2_raw: u16::from_le_bytes(wire::bytes(p, 6)),
            chan3_raw: u16::from_le_bytes(wire::bytes(p, 8)),
            chan4_raw: u16::from_le_bytes(wire::bytes(p, 10)),
            chan5_raw: u16::from_le_bytes(wire::bytes(p, 12)),
            chan6_raw: u16::from_le_bytes(wire::bytes(p, 14)),
            chan7_raw: u16::from_le_bytes(wire::bytes(p, 16)),
            chan8_raw: u16::from_le_bytes(wire::bytes(p, 18)),
            chan9_raw: u16::from_le_bytes(wire::bytes(p, 20)),
            chan10_raw: u16::from_le_bytes(wire::bytes(p, 22)),
            chan11_raw: u16::from_le_bytes(wire::bytes(p, 24)),
            chan12_raw: u16::from_le_bytes(wire::bytes(p, 26)),
            chan13_raw: u16::from_le_bytes(wire::bytes(p, 28)),
            chan14_raw: u16::from_le_bytes(wire::bytes(p, 30)),
            chan15_raw: u16::from_le_bytes(wire::bytes(p, 32)),
            chan16_raw: u16::from_le_bytes(wire::bytes(p, 34)),
            chan17_raw: u16::from_le_bytes(wire::bytes(p, 36)),
            chan18_raw: u16::from_le_bytes(wire::bytes(p, 38)),
            chancount: p[40],
            rssi: p[41],
        }
    }
}

/// Send a command with up to seven parameters to the MAV. COMMAND_INT is generally preferred when sending MAV_CMD commands that include positional information; it offers higher precision and allows the MAV_FRAME to be specified (which may otherwise be ambiguous, particularly for altitude). The command microservice is documented at https://mavlink.io/en/services/command.html
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct CommandLong {
    /// Parameter 1 (for the specific command).
    pub param1: f32,
    /// Parameter 2 (for the specific command).
    pub param2: f32,
    /// Parameter 3 (for the specific command).
    pub param3: f32,
    /// Parameter 4 (for the specific command).
    pub param4: f32,
    /// Parameter 5 (for the specific command).
    pub param5: f32,
    /// Parameter 6 (for the specific command).
    pub param6: f32,
    /// Parameter 7 (for the specific command).
    pub param7: f32,
    /// Command ID (of command to send).
    pub command: u16,
    /// System which should execute the command
    pub target_system: u8,
    /// Component which should execute the command, 0 for all components
    pub target_component: u8,
    /// 0: First transmission of this command. 1-255: Confirmation transmissions (e.g. for kill command)
    pub confirmation: u8,
}

impl Message for CommandLong {
    const ID: u32 = 76;
    const NAME: &'static str = "COMMAND_LONG";
    const CRC_EXTRA: u8 = 152;
    const LEN: usize = 33;
    const BASE_LEN: usize = 33;

    fn encode(&self, out: &mut [u8]) {
        out[0..4].copy_from_slice(&self.param1.to_le_bytes());
        out[4..8].copy_from_slice(&self.param2.to_le_bytes());
        out[8..12].copy_from_slice(&self.param3.to_le_bytes());
        out[12..16].copy_from_slice(&self.param4.to_le_bytes());
        out[16..20].copy_from_slice(&self.param5.to_le_bytes());
        out[20..24].copy_from_slice(&self.param6.to_le_bytes());
        out[24..28].copy_from_slice(&self.param7.to_le_bytes());
        out[28..30].copy_from_slice(&self.command.to_le_bytes());
        out[30] = self.target_system;
        out[31] = self.target_component;
        out[32] = self.confirmation;
    }

    fn decode(p: &[u8]) -> Self {
        Self {
            param1: f32::from_le_bytes(wire::bytes(p, 0)),
            param2: f32::from_le_bytes(wire::bytes(p, 4)),
            param3: f32::from_le_bytes(wire::bytes(p, 8)),
            param4: f32::from_le_bytes(wire::bytes(p, 12)),
            param5: f32::from_le_bytes(wire::bytes(p, 16)),
            param6: f32::from_le_bytes(wire::bytes(p, 20)),
            param7: f32::from_le_bytes(wire::bytes(p, 24)),
            command: u16::from_le_bytes(wire::bytes(p, 28)),
            target_system: p[30],
            target_component: p[31],
            confirmation: p[32],
        }
    }
}

/// Report status of a command. Includes feedback whether the command was executed. The command microservice is documented at https://mavlink.io/en/services/command.html
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct CommandAck {
    /// Command ID (of acknowledged command).
    pub command: u16,
    /// Result of command.
    pub result: u8,
    /// The progress percentage when result is MAV_RESULT_IN_PROGRESS. Values: [0-100], or UINT8_MAX if the progress is unknown. In %. An extension: zero from a sender that doesn't know it.
    pub progress: u8,
    /// Additional result information. Can be set with a command-specific enum containing command-specific error reasons for why the command might be denied. If used, the associated enum must be documented in the corresponding MAV_CMD (this enum should have a 0 value to indicate "unused" or "unknown"). An extension: zero from a sender that doesn't know it.
    pub result_param2: i32,
    /// System ID of the target recipient. This is the ID of the system that sent the command for which this COMMAND_ACK is an acknowledgement. An extension: zero from a sender that doesn't know it.
    pub target_system: u8,
    /// Component ID of the target recipient. This is the ID of the system that sent the command for which this COMMAND_ACK is an acknowledgement. An extension: zero from a sender that doesn't know it.
    pub target_component: u8,
}

impl Message for CommandAck {
    const ID: u32 = 77;
    const NAME: &'static str = "COMMAND_ACK";
    const CRC_EXTRA: u8 = 143;
    const LEN: usize = 10;
    const BASE_LEN: usize = 3;

    fn encode(&self, out: &mut [u8]) {
        out[0..2].copy_from_slice(&self.command.to_le_bytes());
        out[2] = self.result;
        out[3] = self.progress;
        out[4..8].copy_from_slice(&self.result_param2.to_le_bytes());
        out[8] = self.target_system;
        out[9] = self.target_component;
    }

    fn decode(p: &[u8]) -> Self {
        Self {
            command: u16::from_le_bytes(wire::bytes(p, 0)),
            result: p[2],
            progress: p[3],
            result_param2: i32::from_le_bytes(wire::bytes(p, 4)),
            target_system: p[8],
            target_component: p[9],
        }
    }
}

/// Any of the messages above, as a frame's payload says.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum MavMessage {
    Heartbeat(Heartbeat),
    SysStatus(SysStatus),
    ParamRequestRead(ParamRequestRead),
    ParamRequestList(ParamRequestList),
    ParamValue(ParamValue),
    ParamSet(ParamSet),
    Attitude(Attitude),
    GlobalPositionInt(GlobalPositionInt),
    RcChannels(RcChannels),
    CommandLong(CommandLong),
    CommandAck(CommandAck),
}

impl MavMessage {
    /// The message a payload with this ID holds, if it's one of these. The payload can be cut short, as
    /// MAVLink 2 does, or come from a sender that knows no extensions: what's missing is zero.
    pub fn parse(id: u32, payload: &[u8]) -> Option<Self> {
        Some(match id {
            Heartbeat::ID => Self::Heartbeat(Heartbeat::from_payload(payload)),
            SysStatus::ID => Self::SysStatus(SysStatus::from_payload(payload)),
            ParamRequestRead::ID => Self::ParamRequestRead(ParamRequestRead::from_payload(payload)),
            ParamRequestList::ID => Self::ParamRequestList(ParamRequestList::from_payload(payload)),
            ParamValue::ID => Self::ParamValue(ParamValue::from_payload(payload)),
            ParamSet::ID => Self::ParamSet(ParamSet::from_payload(payload)),
            Attitude::ID => Self::Attitude(Attitude::from_payload(payload)),
            GlobalPositionInt::ID => Self::GlobalPositionInt(GlobalPositionInt::from_payload(payload)),
            RcChannels::ID => Self::RcChannels(RcChannels::from_payload(payload)),
            CommandLong::ID => Self::CommandLong(CommandLong::from_payload(payload)),
            CommandAck::ID => Self::CommandAck(CommandAck::from_payload(payload)),
            _ => return None,
        })
    }

    pub fn id(&self) -> u32 {
        match self {
            Self::Heartbeat(_) => Heartbeat::ID,
            Self::SysStatus(_) => SysStatus::ID,
            Self::ParamRequestRead(_) => ParamRequestRead::ID,
            Self::ParamRequestList(_) => ParamRequestList::ID,
            Self::ParamValue(_) => ParamValue::ID,
            Self::ParamSet(_) => ParamSet::ID,
            Self::Attitude(_) => Attitude::ID,
            Self::GlobalPositionInt(_) => GlobalPositionInt::ID,
            Self::RcChannels(_) => RcChannels::ID,
            Self::CommandLong(_) => CommandLong::ID,
            Self::CommandAck(_) => CommandAck::ID,
        }
    }
}

/// What a message with this ID mixes into its CRC, if it's one of these.
pub fn crc_extra(id: u32) -> Option<u8> {
    Some(match id {
        Heartbeat::ID => Heartbeat::CRC_EXTRA,
        SysStatus::ID => SysStatus::CRC_EXTRA,
        ParamRequestRead::ID => ParamRequestRead::CRC_EXTRA,
        ParamRequestList::ID => ParamRequestList::CRC_EXTRA,
        ParamValue::ID => ParamValue::CRC_EXTRA,
        ParamSet::ID => ParamSet::CRC_EXTRA,
        Attitude::ID => Attitude::CRC_EXTRA,
        GlobalPositionInt::ID => GlobalPositionInt::CRC_EXTRA,
        RcChannels::ID => RcChannels::CRC_EXTRA,
        CommandLong::ID => CommandLong::CRC_EXTRA,
        CommandAck::ID => CommandAck::CRC_EXTRA,
        _ => return None,
    })
}
