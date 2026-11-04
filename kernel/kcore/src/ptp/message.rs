//! PTP's messages on the wire, as IEEE 1588-2019 §13 lays them out, with 802.1AS-2020's two TLVs: the
//! Follow_Up information TLV (§11.4.4.3) and the path trace TLV (§10.6.3.2). Everything is big-endian.

/// A clock's EUI-64.
pub type ClockIdentity = [u8; 8];

pub const HEADER_LEN: usize = 34;
const TIMESTAMP_LEN: usize = 10;
const PORT_IDENTITY_LEN: usize = 10;

pub const SYNC: u8 = 0x0;
pub const DELAY_REQ: u8 = 0x1;
pub const PDELAY_REQ: u8 = 0x2;
pub const PDELAY_RESP: u8 = 0x3;
pub const FOLLOW_UP: u8 = 0x8;
pub const DELAY_RESP: u8 = 0x9;
pub const PDELAY_RESP_FOLLOW_UP: u8 = 0xa;
pub const ANNOUNCE: u8 = 0xb;
pub const SIGNALING: u8 = 0xc;
pub const MANAGEMENT: u8 = 0xd;

/// In the first byte of the flags.
pub const FLAG_TWO_STEP: u16 = 0x0200;
pub const FLAG_UNICAST: u16 = 0x0400;
/// In the second.
pub const FLAG_LEAP61: u16 = 0x0001;
pub const FLAG_LEAP59: u16 = 0x0002;
pub const FLAG_UTC_OFFSET_VALID: u16 = 0x0004;
pub const FLAG_PTP_TIMESCALE: u16 = 0x0008;
pub const FLAG_TIME_TRACEABLE: u16 = 0x0010;
pub const FLAG_FREQUENCY_TRACEABLE: u16 = 0x0020;
/// Those of the second byte that an Announce carries from the grandmaster.
pub const TIME_PROPERTY_FLAGS: u16 = 0x003f;

/// Major version 2, minor 1: IEEE 1588-2019. Only the major version is looked at coming in.
pub const VERSION: u8 = 0x12;

const TLV_ORGANIZATION_EXTENSION: u16 = 0x0003;
const TLV_PATH_TRACE: u16 = 0x0008;
/// IEEE 802.1's OUI, and the Follow_Up information TLV's subtype.
const IEEE_802_1: [u8; 3] = [0x00, 0x80, 0xc2];
const FOLLOW_UP_INFO_SUBTYPE: [u8; 3] = [0x00, 0x00, 0x01];
pub const FOLLOW_UP_INFO_TLV_LEN: usize = 32;
/// The most path trace entries kept from an Announce: one per hop.
pub const MAX_PATH_TRACE: usize = 8;

/// A port: a clock and which of its ports. Ordered as §7.5.2.4 compares them, clock first.
#[derive(Clone, Copy, PartialEq, Eq, Debug, PartialOrd, Ord, Default, Hash)]
pub struct PortIdentity {
    pub clock: ClockIdentity,
    pub port: u16,
}

/// A clock's quality, as an Announce gives its grandmaster's (§7.6.2).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ClockQuality {
    pub class: u8,
    pub accuracy: u8,
    pub variance: u16,
}

impl ClockQuality {
    /// A clock that can be a slave, and doesn't know how good it is: class 248, accuracy unknown, the
    /// worst variance.
    pub const DEFAULT: Self = Self {
        class: 248,
        accuracy: 0xfe,
        variance: 0xffff,
    };
}

/// A time on the wire: 48 bits of seconds and 32 of nanoseconds, from PTP's epoch.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Timestamp {
    pub seconds: u64,
    pub nanos: u32,
}

const NANOS: i64 = 1_000_000_000;

impl Timestamp {
    /// From nanoseconds since the epoch. Before it is the epoch itself, as the wire can't say otherwise.
    pub fn from_nanos(nanos: i64) -> Self {
        let nanos = nanos.max(0);
        Self {
            seconds: (nanos / NANOS) as u64,
            nanos: (nanos % NANOS) as u32,
        }
    }

    pub fn to_nanos(self) -> i64 {
        (self.seconds as i64)
            .saturating_mul(NANOS)
            .saturating_add(i64::from(self.nanos))
    }
}

/// What's common to every message (§13.3).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Header {
    /// `majorSdoId`, which was `transportSpecific`: 1 for 802.1AS.
    pub sdo: u8,
    pub kind: u8,
    pub version: u8,
    pub length: u16,
    pub domain: u8,
    pub flags: u16,
    /// In nanoseconds times 2^16.
    pub correction: i64,
    pub source: PortIdentity,
    pub sequence: u16,
    pub log_interval: i8,
}

impl Header {
    /// The correction, in whole nanoseconds.
    pub fn correction_nanos(&self) -> i64 {
        self.correction >> 16
    }
}

/// An Announce's body (§13.5).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Announce {
    pub origin: Timestamp,
    pub utc_offset: i16,
    pub priority1: u8,
    pub quality: ClockQuality,
    pub priority2: u8,
    pub grandmaster: ClockIdentity,
    pub steps_removed: u16,
    pub time_source: u8,
    /// The path trace TLV's clocks, as many as fitted, and how many there were in all.
    pub path: [ClockIdentity; MAX_PATH_TRACE],
    pub path_len: usize,
}

/// 802.1AS's Follow_Up information (§11.4.4.3).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct FollowUpInfo {
    /// The grandmaster's rate over this clock's, less one, times 2^41.
    pub cumulative_scaled_rate_offset: i32,
    pub gm_time_base_indicator: u16,
    /// In nanoseconds times 2^16, 96 bits of it, of which this keeps the low 64.
    pub last_gm_phase_change: i64,
    pub scaled_last_gm_freq_change: i32,
}

/// What a message says beyond its header.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Body {
    Sync {
        origin: Timestamp,
    },
    DelayReq {
        origin: Timestamp,
    },
    FollowUp {
        precise_origin: Timestamp,
        info: Option<FollowUpInfo>,
    },
    DelayResp {
        receive: Timestamp,
        requesting: PortIdentity,
    },
    PdelayReq {
        origin: Timestamp,
    },
    PdelayResp {
        request_receipt: Timestamp,
        requesting: PortIdentity,
    },
    PdelayRespFollowUp {
        response_origin: Timestamp,
        requesting: PortIdentity,
    },
    Announce(Announce),
    /// Signaling, management, and any kind this doesn't take part in.
    Other,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Message {
    pub header: Header,
    pub body: Body,
}

/// Whether a message of this kind is an event message, which is timestamped going and coming (§7.4.1).
pub fn is_event(kind: u8) -> bool {
    kind < 0x8
}

fn be16(data: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes(data.get(at..at + 2)?.try_into().ok()?))
}

fn be32(data: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(data.get(at..at + 4)?.try_into().ok()?))
}

fn be64(data: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_be_bytes(data.get(at..at + 8)?.try_into().ok()?))
}

fn clock_identity(data: &[u8], at: usize) -> Option<ClockIdentity> {
    data.get(at..at + 8)?.try_into().ok()
}

fn port_identity(data: &[u8], at: usize) -> Option<PortIdentity> {
    Some(PortIdentity {
        clock: clock_identity(data, at)?,
        port: be16(data, at + 8)?,
    })
}

fn timestamp(data: &[u8], at: usize) -> Option<Timestamp> {
    let high = u64::from(be16(data, at)?);
    let low = u64::from(be32(data, at + 2)?);
    let nanos = be32(data, at + 6)?;
    // §5.3.3: nanoseconds are always less than a second.
    if nanos >= NANOS as u32 {
        return None;
    }
    Some(Timestamp {
        seconds: high << 32 | low,
        nanos,
    })
}

/// The length each kind has to have at least, past which TLVs may follow.
fn body_len(kind: u8) -> usize {
    match kind {
        SYNC | DELAY_REQ | FOLLOW_UP => TIMESTAMP_LEN,
        DELAY_RESP | PDELAY_REQ | PDELAY_RESP | PDELAY_RESP_FOLLOW_UP => TIMESTAMP_LEN + PORT_IDENTITY_LEN,
        ANNOUNCE => 30,
        _ => 0,
    }
}

/// Reads a message, which may have padding after it. `None` for anything that isn't PTP version 2 or
/// whose lengths don't agree.
pub fn parse(data: &[u8]) -> Option<Message> {
    let first = *data.first()?;
    let version = *data.get(1)?;
    if version & 0x0f != 2 {
        return None;
    }
    let length = be16(data, 2)?;
    let kind = first & 0x0f;
    if usize::from(length) < HEADER_LEN + body_len(kind) || usize::from(length) > data.len() {
        return None;
    }
    let data = &data[..usize::from(length)];
    let header = Header {
        sdo: first >> 4,
        kind,
        version,
        length,
        domain: data[4],
        flags: be16(data, 6)?,
        correction: be64(data, 8)? as i64,
        source: port_identity(data, 20)?,
        sequence: be16(data, 30)?,
        log_interval: data[33] as i8,
    };
    let at = HEADER_LEN;
    let body = match kind {
        SYNC => Body::Sync {
            origin: timestamp(data, at)?,
        },
        DELAY_REQ => Body::DelayReq {
            origin: timestamp(data, at)?,
        },
        FOLLOW_UP => Body::FollowUp {
            precise_origin: timestamp(data, at)?,
            info: tlvs(&data[at + TIMESTAMP_LEN..]).find_map(follow_up_info),
        },
        DELAY_RESP => Body::DelayResp {
            receive: timestamp(data, at)?,
            requesting: port_identity(data, at + TIMESTAMP_LEN)?,
        },
        PDELAY_REQ => Body::PdelayReq {
            origin: timestamp(data, at)?,
        },
        PDELAY_RESP => Body::PdelayResp {
            request_receipt: timestamp(data, at)?,
            requesting: port_identity(data, at + TIMESTAMP_LEN)?,
        },
        PDELAY_RESP_FOLLOW_UP => Body::PdelayRespFollowUp {
            response_origin: timestamp(data, at)?,
            requesting: port_identity(data, at + TIMESTAMP_LEN)?,
        },
        ANNOUNCE => {
            let mut announce = Announce {
                origin: timestamp(data, at)?,
                utc_offset: be16(data, at + 10)? as i16,
                priority1: data[at + 13],
                quality: ClockQuality {
                    class: data[at + 14],
                    accuracy: data[at + 15],
                    variance: be16(data, at + 16)?,
                },
                priority2: data[at + 18],
                grandmaster: clock_identity(data, at + 19)?,
                steps_removed: be16(data, at + 27)?,
                time_source: data[at + 29],
                path: [[0; 8]; MAX_PATH_TRACE],
                path_len: 0,
            };
            for (kind, value) in tlvs(&data[at + 30..]) {
                if kind == TLV_PATH_TRACE {
                    for identity in value.as_chunks::<8>().0 {
                        if announce.path_len < MAX_PATH_TRACE {
                            announce.path[announce.path_len] = *identity;
                        }
                        announce.path_len += 1;
                    }
                }
            }
            Body::Announce(announce)
        }
        _ => Body::Other,
    };
    Some(Message { header, body })
}

/// The TLVs in what follows a body, as type and value, until one doesn't fit.
fn tlvs(mut data: &[u8]) -> impl Iterator<Item = (u16, &[u8])> {
    core::iter::from_fn(move || {
        let kind = be16(data, 0)?;
        let length = usize::from(be16(data, 2)?);
        let value = data.get(4..4 + length)?;
        data = &data[4 + length..];
        Some((kind, value))
    })
}

fn follow_up_info((kind, value): (u16, &[u8])) -> Option<FollowUpInfo> {
    if kind != TLV_ORGANIZATION_EXTENSION
        || value.len() < 28
        || value[..3] != IEEE_802_1
        || value[3..6] != FOLLOW_UP_INFO_SUBTYPE
    {
        return None;
    }
    Some(FollowUpInfo {
        cumulative_scaled_rate_offset: be32(value, 6)? as i32,
        gm_time_base_indicator: be16(value, 10)?,
        last_gm_phase_change: be64(value, 16)? as i64,
        scaled_last_gm_freq_change: be32(value, 24)? as i32,
    })
}

fn put_timestamp(out: &mut [u8], time: Timestamp) {
    out[0..2].copy_from_slice(&((time.seconds >> 32) as u16).to_be_bytes());
    out[2..6].copy_from_slice(&(time.seconds as u32).to_be_bytes());
    out[6..10].copy_from_slice(&time.nanos.to_be_bytes());
}

fn put_port_identity(out: &mut [u8], identity: PortIdentity) {
    out[0..8].copy_from_slice(&identity.clock);
    out[8..10].copy_from_slice(&identity.port.to_be_bytes());
}

/// The most a message written here can be: an Announce with a whole path trace.
pub const MAX_MESSAGE: usize = HEADER_LEN + 30 + 4 + 8 * MAX_PATH_TRACE;

/// Writes a message, setting the header's kind and length from the body, and returns its length. `out`
/// has to have room for [`MAX_MESSAGE`].
pub fn write(header: &Header, body: &Body, out: &mut [u8]) -> usize {
    let at = HEADER_LEN;
    let (kind, length) = match *body {
        Body::Sync { origin } => {
            put_timestamp(&mut out[at..], origin);
            (SYNC, at + TIMESTAMP_LEN)
        }
        Body::DelayReq { origin } => {
            put_timestamp(&mut out[at..], origin);
            (DELAY_REQ, at + TIMESTAMP_LEN)
        }
        Body::PdelayReq { origin } => {
            put_timestamp(&mut out[at..], origin);
            // Ten reserved bytes, so that it's as long as the answer.
            out[at + TIMESTAMP_LEN..at + 20].fill(0);
            (PDELAY_REQ, at + 20)
        }
        Body::FollowUp { precise_origin, info } => {
            put_timestamp(&mut out[at..], precise_origin);
            let mut length = at + TIMESTAMP_LEN;
            if let Some(info) = info {
                let tlv = &mut out[length..length + FOLLOW_UP_INFO_TLV_LEN];
                tlv[0..2].copy_from_slice(&TLV_ORGANIZATION_EXTENSION.to_be_bytes());
                tlv[2..4].copy_from_slice(&28u16.to_be_bytes());
                tlv[4..7].copy_from_slice(&IEEE_802_1);
                tlv[7..10].copy_from_slice(&FOLLOW_UP_INFO_SUBTYPE);
                tlv[10..14].copy_from_slice(&info.cumulative_scaled_rate_offset.to_be_bytes());
                tlv[14..16].copy_from_slice(&info.gm_time_base_indicator.to_be_bytes());
                let phase = i128::from(info.last_gm_phase_change).to_be_bytes();
                tlv[16..28].copy_from_slice(&phase[4..]);
                tlv[28..32].copy_from_slice(&info.scaled_last_gm_freq_change.to_be_bytes());
                length += FOLLOW_UP_INFO_TLV_LEN;
            }
            (FOLLOW_UP, length)
        }
        Body::DelayResp { receive, requesting } => {
            put_timestamp(&mut out[at..], receive);
            put_port_identity(&mut out[at + TIMESTAMP_LEN..], requesting);
            (DELAY_RESP, at + 20)
        }
        Body::PdelayResp {
            request_receipt,
            requesting,
        } => {
            put_timestamp(&mut out[at..], request_receipt);
            put_port_identity(&mut out[at + TIMESTAMP_LEN..], requesting);
            (PDELAY_RESP, at + 20)
        }
        Body::PdelayRespFollowUp {
            response_origin,
            requesting,
        } => {
            put_timestamp(&mut out[at..], response_origin);
            put_port_identity(&mut out[at + TIMESTAMP_LEN..], requesting);
            (PDELAY_RESP_FOLLOW_UP, at + 20)
        }
        Body::Announce(ref announce) => {
            let a = &mut out[at..at + 30];
            put_timestamp(a, announce.origin);
            a[10..12].copy_from_slice(&announce.utc_offset.to_be_bytes());
            a[12] = 0;
            a[13] = announce.priority1;
            a[14] = announce.quality.class;
            a[15] = announce.quality.accuracy;
            a[16..18].copy_from_slice(&announce.quality.variance.to_be_bytes());
            a[18] = announce.priority2;
            a[19..27].copy_from_slice(&announce.grandmaster);
            a[27..29].copy_from_slice(&announce.steps_removed.to_be_bytes());
            a[29] = announce.time_source;
            let mut length = at + 30;
            let entries = announce.path_len.min(MAX_PATH_TRACE);
            if entries > 0 {
                out[length..length + 2].copy_from_slice(&TLV_PATH_TRACE.to_be_bytes());
                out[length + 2..length + 4].copy_from_slice(&((8 * entries) as u16).to_be_bytes());
                length += 4;
                for identity in &announce.path[..entries] {
                    out[length..length + 8].copy_from_slice(identity);
                    length += 8;
                }
            }
            (ANNOUNCE, length)
        }
        Body::Other => (header.kind, at),
    };
    out[0] = header.sdo << 4 | kind;
    out[1] = header.version;
    out[2..4].copy_from_slice(&(length as u16).to_be_bytes());
    out[4] = header.domain;
    out[5] = 0;
    out[6..8].copy_from_slice(&header.flags.to_be_bytes());
    out[8..16].copy_from_slice(&header.correction.to_be_bytes());
    out[16..20].fill(0);
    put_port_identity(&mut out[20..], header.source);
    out[30..32].copy_from_slice(&header.sequence.to_be_bytes());
    // controlField is only for version 1's sake, and ptp4l 4.2 sends zero in it whatever the message.
    out[32] = 0;
    out[33] = header.log_interval as u8;
    length
}
