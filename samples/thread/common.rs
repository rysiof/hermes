//! The network both nodes are given, as OpenThread's `dataset` commands would give it them: Thread's
//! example network key, a PAN ID, the channel the radio is on, and a mesh-local prefix.

use hermes::net::thread_native::Dataset;

pub const ECHO_PORT: u16 = 4242;

pub const DATASET: Dataset = Dataset {
    network_key: [
        0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff,
    ],
    pan_id: 0xface,
    channel: hermes::net::ieee802154::CHANNEL,
    mesh_local_prefix: [0xfd, 0xde, 0xad, 0x00, 0xbe, 0xef, 0x00, 0x00],
    key_sequence: 0,
};
